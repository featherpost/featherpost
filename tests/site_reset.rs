//! The site reset: settings back to their defaults and the traces of
//! testing cleared, behind the admin check, the typed title, the busy check
//! and the backup gate; posts and media stay.

mod common;

use common::*;
use featherpost::repo;
use featherpost::services::backup::run::LAST_SEQ_KEY;
use featherpost::services::backup::{UNSET_NOTIFIED_KEY, alerts};
use featherpost::services::posts::{self, Draft};
use featherpost::services::site_reset::{self, Gate};
use featherpost::services::users::User;
use featherpost::services::{ServiceError, settings, staging, themes, views};

const HOST: &str = "localhost";
const TITLE: &str = "Blog";
/// What an admin types to confirm a reset of [`TITLE`].
const WORD: &str = "BLOG";

const S3: [(&str, &str); 4] = [
    ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
    ("BACKUP_S3_BUCKET", "b"),
    ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
    ("BACKUP_S3_SECRET_KEY", "secret-key"),
];

/// An app whose site title is [`TITLE`], with its admin.
async fn setup(vars: &[(&str, &str)]) -> (TestApp, User) {
    let app = app_with(vars).await;
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    repo::settings::set(&app.db.write, "site_title", TITLE)
        .await
        .unwrap();
    let admin = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    (app, admin)
}

async fn install(app: &TestApp, admin: &User, name: &str, version: &str) {
    themes::install(
        &app.state.theme_parts(),
        admin,
        &theme_zip(name, version),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
}

async fn count(app: &TestApp, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

async fn raw(app: &TestApp, key: &str) -> Option<String> {
    repo::settings::get_raw(&app.db.read, key).await.unwrap()
}

async fn reset(app: &TestApp, actor: &User, typed: &str) -> Result<(), ServiceError> {
    site_reset::reset(&app.state.reset_parts(), actor, typed)
        .await
        .map(|_| ())
}

async fn gate(app: &TestApp, actor: &User) -> Gate {
    site_reset::preview(&app.state.reset_parts(), actor)
        .await
        .unwrap()
        .gate
}

fn invalid(result: Result<(), ServiceError>) -> &'static str {
    match result {
        Err(ServiceError::InvalidInput(key)) => key,
        other => panic!("expected an invalid input, got {other:?}"),
    }
}

/// Store a media row (and a file) for a JPEG; returns its ID.
async fn store_media(app: &TestApp) -> (i64, String) {
    let path = "ab/abcdef.jpg".to_string();
    let file = data_dir(app).join("media").join(&path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"\xff\xd8\xff\xe0jpeg").unwrap();
    let mut conn = app.db.write.acquire().await.unwrap();
    let id = repo::media::insert_or_get(
        &mut conn,
        &repo::media::NewMedia {
            sha256: "abcdef",
            path: &path,
            mime: "image/jpeg",
            size_bytes: 9,
            width: 800,
            height: 600,
            original_name: "photo.jpg",
            uploaded_by: None,
            clean: true,
        },
    )
    .await
    .unwrap();
    (id, path)
}

/// Make the backup cover the current state.
async fn backed_up(app: &TestApp) {
    let seq = repo::backups::content_seq(&app.db.read).await.unwrap();
    repo::settings::set(&app.db.write, LAST_SEQ_KEY, &seq)
        .await
        .unwrap();
}

#[tokio::test]
async fn reset_restores_defaults_and_keeps_content() {
    let (app, admin) = setup(&[]).await;
    let db = &app.db;
    repo::settings::set(&db.write, "site_language", "vi")
        .await
        .unwrap();
    repo::settings::set(&db.write, "site_timezone", "Asia/Ho_Chi_Minh")
        .await
        .unwrap();
    repo::settings::set(&db.write, "site_description", "Trying things out")
        .await
        .unwrap();
    repo::settings::set(&db.write, "font_body", "serif")
        .await
        .unwrap();
    repo::settings::set(&db.write, "alert_email_to", "me@example.com")
        .await
        .unwrap();
    install(&app, &admin, "paper", "1.0.0").await;
    themes::activate(&app.state.theme_parts(), &admin, "paper@1.0.0")
        .await
        .unwrap();
    assert_eq!(app.state.theme_parts().active().key(), "paper@1.0.0");
    let theme_dir = app.state.theme_parts().themes_dir.join("paper");
    assert!(theme_dir.exists());
    save_site_image(&app, "logo", &png(64, 64)).await;
    assert_eq!(count(&app, "site_images").await, 1);

    let (media, media_path) = store_media(&app).await;
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "image", "attrs": {"src": format!("/media/{media_path}"), "alt": ""}}
    ]})
    .to_string();
    let post = posts::create_with(
        db,
        &admin,
        &Draft {
            title: "Hello world",
            summary: "",
            slug: None,
            content_json: &content,
            tags: &[],
            cover_media_id: Some(media),
        },
    )
    .await
    .unwrap();
    posts::publish(db, &admin, post).await.unwrap();

    let cleared = site_reset::reset(&app.state.reset_parts(), &admin, WORD)
        .await
        .unwrap();
    assert_eq!(cleared.themes, vec![("paper".into(), "1.0.0".into())]);
    assert_eq!(cleared.site_images, 1);

    let site = settings::site(db).await.unwrap();
    assert_eq!(site.description, "");
    assert_eq!(site.title, TITLE);
    assert_eq!(raw(&app, "site_language").await.as_deref(), Some("\"vi\""));
    assert_eq!(
        raw(&app, "site_timezone").await.as_deref(),
        Some("\"Asia/Ho_Chi_Minh\"")
    );
    assert_eq!(raw(&app, "font_body").await, None);
    assert_eq!(raw(&app, "alert_email_to").await, None);
    assert_eq!(raw(&app, "active_theme").await, None);
    assert_eq!(app.state.theme_parts().active().key(), "default");
    assert!(!theme_dir.exists(), "the theme folder is removed");
    assert_eq!(count(&app, "themes").await, 0);
    assert_eq!(count(&app, "site_images").await, 0);

    assert!(repo::media::exists(&db.read, media).await.unwrap());
    assert!(data_dir(&app).join("media").join(&media_path).exists());
    assert_eq!(count(&app, "posts").await, 1);
    let (status, _, page) = get(&app, HOST, "/posts/hello-world").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("Hello world"));
    assert!(!page.contains("theme-marker"), "the built-in theme renders");
}

#[tokio::test]
async fn reset_clears_active_and_preview_theme() {
    let (app, admin) = setup(&[]).await;
    install(&app, &admin, "paper", "1.0.0").await;
    install(&app, &admin, "ink", "2.0.0").await;
    themes::activate(&app.state.theme_parts(), &admin, "paper@1.0.0")
        .await
        .unwrap();
    let parts = app.state.theme_parts();
    assert!(
        themes::load_preview(&parts, "ink@2.0.0")
            .await
            .unwrap()
            .is_some()
    );
    assert!(parts.preview().is_some());

    reset(&app, &admin, WORD).await.unwrap();
    assert!(parts.preview().is_none());
    assert_eq!(parts.active().key(), "default");
    assert!(!parts.themes_dir.join("ink").exists());
    assert!(!parts.themes_dir.join("paper").exists());
}

#[tokio::test]
async fn views_counted_before_reset_are_gone() {
    let (app, admin) = setup(&[]).await;
    app.state.views.record(None, None);
    reset(&app, &admin, WORD).await.unwrap();
    views::flush(&app.db, &app.state.views, jiff::Timestamp::now())
        .await
        .unwrap();
    assert_eq!(count(&app, "site_views").await, 0);
}

#[tokio::test]
async fn audit_log_keeps_only_reset_row() {
    let (app, admin) = setup(&[]).await;
    install(&app, &admin, "paper", "1.0.0").await;
    assert!(count(&app, "audit_log").await > 0);
    reset(&app, &admin, WORD).await.unwrap();
    let rows: Vec<(Option<i64>, String, Option<String>, String)> =
        sqlx::query_as("SELECT user_id, action, target, detail FROM audit_log")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (user, action, target, detail) = &rows[0];
    assert_eq!(*user, Some(admin.id));
    assert_eq!(action, "site.reset");
    assert_eq!(target.as_deref(), Some("settings:system"));
    let detail: serde_json::Value = serde_json::from_str(detail).unwrap();
    assert_eq!(detail["themes"], serde_json::json!([["paper", "1.0.0"]]));
    assert!(detail["audit_rows"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn typed_word_is_exact() {
    let (app, admin) = setup(&[]).await;
    repo::settings::set(&app.db.write, "site_description", "Kept until reset")
        .await
        .unwrap();
    for typed in ["blog", "Blog", "B LOG", "BLOG ", " BLOG", ""] {
        assert_eq!(
            invalid(reset(&app, &admin, typed).await),
            "error.reset_title",
            "{typed:?}"
        );
    }
    assert_eq!(
        settings::site(&app.db).await.unwrap().description,
        "Kept until reset",
        "nothing changed"
    );
    reset(&app, &admin, "BLOG").await.unwrap();
    assert_eq!(settings::site(&app.db).await.unwrap().description, "");
}

#[tokio::test]
async fn confirm_word_of_a_vietnamese_title() {
    let (app, admin) = setup(&[]).await;
    repo::settings::set(&app.db.write, "site_title", "Ghi chép nhỏ của Đức")
        .await
        .unwrap();
    let preview = site_reset::preview(&app.state.reset_parts(), &admin)
        .await
        .unwrap();
    assert_eq!(preview.confirm_word, "GHICHEPNHOCUADUC");
    assert_eq!(
        invalid(reset(&app, &admin, "Ghi chép nhỏ của Đức").await),
        "error.reset_title"
    );
    reset(&app, &admin, "GHICHEPNHOCUADUC").await.unwrap();
}

#[tokio::test]
async fn a_second_reset_keeps_the_first_on_record() {
    // No backup place: a second reset is allowed at once.
    let (app, admin) = setup(&[]).await;
    install(&app, &admin, "paper", "1.0.0").await;
    reset(&app, &admin, WORD).await.unwrap();
    reset(&app, &admin, WORD).await.unwrap();
    let details: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'site.reset' ORDER BY id")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(details.len(), 2, "{details:?}");
    let first: serde_json::Value = serde_json::from_str(&details[0]).unwrap();
    assert_eq!(first["themes"], serde_json::json!([["paper", "1.0.0"]]));
    let second: serde_json::Value = serde_json::from_str(&details[1]).unwrap();
    assert_eq!(
        second["audit_rows"], 0,
        "the first reset's row is not counted as cleared"
    );
    assert_eq!(count(&app, "audit_log").await, 2);
}

#[tokio::test]
async fn non_admin_is_refused() {
    let (app, _) = setup(&[]).await;
    signed_in_as(&app, "editor").await;
    let editor = repo::users::find_by_username(&app.db.read, "editor@example.com")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        reset(&app, &editor, WORD).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        site_reset::preview(&app.state.reset_parts(), &editor).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn busy_backup_refuses() {
    let (app, admin) = setup(&[]).await;
    repo::backups::insert_run(&app.db.write, "manual", "s3", None)
        .await
        .unwrap()
        .unwrap();
    let preview = site_reset::preview(&app.state.reset_parts(), &admin)
        .await
        .unwrap();
    assert!(preview.busy);
    assert_eq!(invalid(reset(&app, &admin, WORD).await), "error.reset_busy");
}

#[tokio::test]
async fn busy_cleanup_refuses() {
    let (app, admin) = setup(&[]).await;
    repo::settings::set(&app.db.write, "site_description", "Test")
        .await
        .unwrap();
    repo::cleanup::insert_running(&app.db.write, "trash", &serde_json::json!([]), 0, None)
        .await
        .unwrap()
        .unwrap();
    let preview = site_reset::preview(&app.state.reset_parts(), &admin)
        .await
        .unwrap();
    assert!(preview.busy);
    assert_eq!(invalid(reset(&app, &admin, WORD).await), "error.reset_busy");
    let kept: Option<String> = repo::settings::get(&app.db.read, "site_description")
        .await
        .unwrap();
    assert_eq!(kept.as_deref(), Some("Test"), "nothing was reset");
}

#[tokio::test]
async fn gate_states() {
    let (app, admin) = setup(&[]).await;
    assert_eq!(gate(&app, &admin).await, Gate::NoBackup { failing: false });
    reset(&app, &admin, WORD).await.unwrap();

    let (app, admin) = setup(&S3).await;
    repo::settings::set(&app.db.write, "site_description", "Test")
        .await
        .unwrap();
    assert_eq!(gate(&app, &admin).await, Gate::NeedsBackup);
    assert_eq!(
        invalid(reset(&app, &admin, WORD).await),
        "error.reset_needs_backup"
    );

    // A successful run that covers the current state.
    let run = repo::backups::insert_run(&app.db.write, "manual", "s3", None)
        .await
        .unwrap()
        .unwrap();
    repo::backups::finish_run(
        &app.db.write,
        run,
        "success",
        &Default::default(),
        Some("20261221T090000Z"),
        None,
    )
    .await
    .unwrap();
    backed_up(&app).await;
    let Gate::Ready { backup_at } = gate(&app, &admin).await else {
        panic!("expected Ready");
    };
    assert!(backup_at.is_some());

    // The newest attempt failed: counted as no backup, the reset is allowed.
    let failed = repo::backups::insert_run(&app.db.write, "scheduled", "s3", None)
        .await
        .unwrap()
        .unwrap();
    repo::backups::finish_run(
        &app.db.write,
        failed,
        "failed",
        &Default::default(),
        None,
        Some("network"),
    )
    .await
    .unwrap();
    repo::settings::set(&app.db.write, "site_description", "Changed again")
        .await
        .unwrap();
    assert_eq!(gate(&app, &admin).await, Gate::NoBackup { failing: true });
    reset(&app, &admin, WORD).await.unwrap();
}

#[tokio::test]
async fn second_reset_without_backup_is_refused() {
    let (app, admin) = setup(&S3).await;
    backed_up(&app).await;
    assert!(matches!(gate(&app, &admin).await, Gate::Ready { .. }));
    reset(&app, &admin, WORD).await.unwrap();
    assert_eq!(gate(&app, &admin).await, Gate::NeedsBackup);
    assert_eq!(
        invalid(reset(&app, &admin, WORD).await),
        "error.reset_needs_backup"
    );
}

#[tokio::test]
async fn still_true_warning_comes_back() {
    let (app, admin) = setup(&[]).await;
    assert!(
        alerts::notify_unconfigured(&app.state.backup_parts())
            .await
            .unwrap()
    );
    assert!(raw(&app, UNSET_NOTIFIED_KEY).await.is_some());
    reset(&app, &admin, WORD).await.unwrap();
    assert_eq!(count(&app, "notifications").await, 0);
    assert!(
        alerts::notify_unconfigured(&app.state.backup_parts())
            .await
            .unwrap(),
        "the warning is raised again"
    );
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM notifications")
        .fetch_all(&app.db.read)
        .await
        .unwrap();
    assert_eq!(kinds, vec!["backup.unconfigured".to_string()]);
}

#[tokio::test]
async fn the_page_counts_in_words_and_leaves_the_about_page_out_of_posts() {
    let (app, admin) = setup(&[]).await;
    install(&app, &admin, "paper", "1.0.0").await;
    about_post(&app, "text", true).await;
    let cookie = signed_in(&app).await;
    let page_of = |path: &'static str| {
        let (app, cookie) = (&app, &cookie);
        async move {
            get_with(app, "localhost", path, &[("cookie", cookie.as_bytes())])
                .await
                .2
        }
    };
    let page = page_of("/admin/settings/reset").await;
    // One of each: the singular, and the About page is not one of the posts.
    assert!(page.contains("removes 1 uploaded theme and"), "{page}");
    assert!(page.contains("<strong>0 posts</strong>"), "{page}");
    assert!(page.contains("<strong>1 member</strong>"), "{page}");
    assert!(
        page.contains("with their invites, Google sign-in and sessions"),
        "{page}"
    );
    assert!(!page.contains("1 members") && !page.contains("1 uploaded themes"));

    backed_up(&app).await;
    reset(&app, &admin, WORD).await.unwrap();
    let log = page_of("/admin/audit").await;
    assert!(log.contains("Reset to defaults (1 theme, "), "{log}");
    assert!(!log.contains("1 themes"), "{log}");
}
