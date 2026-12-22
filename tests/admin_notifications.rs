//! The notification centre: raising, listing, reading, purging, the page
//! and the unread bell.

mod common;

use common::*;
use featherpost::db;
use featherpost::jobs::maintenance::{Schedule, run};
use featherpost::render::i18n::{self, Locale};
use featherpost::repo;
use featherpost::services::notifications::{self, Channels, Severity, TEXT_KEYS, Tab};
use featherpost::services::posts::{self, Draft};
use serde_json::json;

const HOST: &str = "localhost";

async fn raise(app: &TestApp, kind: &str, severity: Severity, params: serde_json::Value) -> i64 {
    let mut tx = app.db.write.begin().await.unwrap();
    let id = notifications::raise(
        &mut tx,
        kind,
        severity,
        &params,
        None,
        false,
        &Channels::default(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn count(app: &TestApp, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

async fn set_created(app: &TestApp, id: i64, at: jiff::Timestamp) {
    sqlx::query("UPDATE notifications SET created_at = ? WHERE id = ?")
        .bind(db::timestamp(at))
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
}

#[tokio::test]
async fn raise_rolled_back_leaves_no_row() {
    let app = app_with(&[]).await;
    let mut tx = app.db.write.begin().await.unwrap();
    notifications::raise(
        &mut tx,
        "disk.level",
        Severity::Warning,
        &json!({"level": "warning"}),
        None,
        true,
        &Channels {
            email: true,
            telegram: true,
        },
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(count(&app, "SELECT COUNT(*) FROM notifications").await, 0);
    assert_eq!(
        count(&app, "SELECT COUNT(*) FROM notification_deliveries").await,
        0
    );
}

#[tokio::test]
async fn external_queues_one_delivery_per_channel() {
    let app = app_with(&[]).await;
    let mut tx = app.db.write.begin().await.unwrap();
    let id = notifications::raise(
        &mut tx,
        "disk.level",
        Severity::Warning,
        &json!({"level": "warning"}),
        None,
        true,
        &Channels {
            email: true,
            telegram: false,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let rows: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT notification_id, channel, status FROM notification_deliveries")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(rows, [(id, "email".to_string(), "pending".to_string())]);
}

#[tokio::test]
async fn not_external_queues_nothing() {
    let app = app_with(&[]).await;
    let mut tx = app.db.write.begin().await.unwrap();
    notifications::raise(
        &mut tx,
        "theme.installed",
        Severity::Info,
        &json!({}),
        None,
        false,
        &Channels {
            email: true,
            telegram: true,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        count(&app, "SELECT COUNT(*) FROM notification_deliveries").await,
        0
    );
}

#[tokio::test]
async fn warnings_tab_lists_only_warning_and_critical() {
    let app = app_with(&[]).await;
    raise(&app, "theme.installed", Severity::Info, json!({})).await;
    let w = raise(&app, "disk.level", Severity::Warning, json!({})).await;
    let c = raise(&app, "disk.level", Severity::Critical, json!({})).await;
    let page = notifications::list(&app.db, &admin_reader(), Tab::Warnings, 1)
        .await
        .unwrap();
    let ids: Vec<i64> = page.items.iter().map(|n| n.id).collect();
    assert_eq!(ids, [c, w]);
    assert_eq!(page.total, 2);
    let all = notifications::list(&app.db, &admin_reader(), Tab::All, 1)
        .await
        .unwrap();
    assert_eq!(all.total, 3);
}

#[tokio::test]
async fn thirty_per_page_newest_first() {
    let app = app_with(&[]).await;
    let mut first = 0;
    for i in 0..31 {
        let id = raise(&app, "theme.installed", Severity::Info, json!({})).await;
        if i == 0 {
            first = id;
        }
    }
    let one = notifications::list(&app.db, &admin_reader(), Tab::All, 1)
        .await
        .unwrap();
    assert_eq!(one.items.len(), 30);
    assert_eq!(one.total, 31);
    assert_eq!(one.pages(), 2);
    assert!(one.items[0].id > one.items[29].id);
    let two = notifications::list(&app.db, &admin_reader(), Tab::All, 2)
        .await
        .unwrap();
    assert_eq!(two.items.len(), 1);
    assert_eq!(two.items[0].id, first);
}

#[tokio::test]
async fn mark_all_read_clears_the_unread_count() {
    let app = app_with(&[]).await;
    raise(&app, "theme.installed", Severity::Info, json!({})).await;
    raise(&app, "disk.level", Severity::Warning, json!({})).await;
    assert_eq!(
        notifications::unread_count(&app.db, &admin_reader())
            .await
            .unwrap(),
        2
    );
    let unread = notifications::list(&app.db, &admin_reader(), Tab::Unread, 1)
        .await
        .unwrap();
    assert_eq!(unread.total, 2);
    assert_eq!(
        notifications::mark_all_read(&app.db, &admin_reader())
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        notifications::unread_count(&app.db, &admin_reader())
            .await
            .unwrap(),
        0
    );
    let unread = notifications::list(&app.db, &admin_reader(), Tab::Unread, 1)
        .await
        .unwrap();
    assert_eq!(unread.total, 0);
}

#[tokio::test]
async fn publishing_a_due_post_raises_one_notification() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let now: jiff::Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    let id = posts::create(&app.db, &user).await.unwrap();
    let content = json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "x"}]}
    ]})
    .to_string();
    let draft = Draft {
        title: "Due post",
        summary: "",
        slug: None,
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&app.db, &user, id, &draft).await.unwrap();
    let when = now + jiff::SignedDuration::from_secs(1);
    posts::schedule(&app.db, &user, id, when, now)
        .await
        .unwrap();
    let later = now + jiff::SignedDuration::from_secs(2);
    assert_eq!(posts::publish_due(&app.db, later).await.unwrap(), [id]);
    let page = notifications::list(&app.db, &admin_reader(), Tab::All, 1)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    let n = &page.items[0];
    assert_eq!(n.kind, "post.scheduled_published");
    assert_eq!(n.severity, Severity::Info);
    assert_eq!(n.params["id"], json!(id));
    assert_eq!(n.params["title"], json!("Due post"));
    assert_eq!(n.link.as_deref(), Some(&*format!("/admin/posts/{id}/edit")));
    assert_eq!(
        count(&app, "SELECT COUNT(*) FROM notification_deliveries").await,
        0
    );
}

#[tokio::test]
async fn uploading_a_theme_raises_theme_installed() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, _) = post_multipart(
        &app,
        HOST,
        "/admin/themes/upload",
        &cookie,
        Some(CSRF),
        "theme.zip",
        &theme_zip("paper", "1.2.0"),
    )
    .await;
    assert!(status.is_redirection(), "{status}");
    let page = notifications::list(&app.db, &admin_reader(), Tab::All, 1)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    let n = &page.items[0];
    assert_eq!(n.kind, "theme.installed");
    assert_eq!(n.params, json!({"name": "paper", "version": "1.2.0"}));
    assert_eq!(n.link.as_deref(), Some("/admin/blog/theme"));
}

#[tokio::test]
async fn maintenance_purges_notifications_older_than_90_days() {
    let app = app_with(&[]).await;
    let now = jiff::Timestamp::from_second(1_796_000_000).unwrap();
    let day = jiff::SignedDuration::from_hours(24);
    let mut tx = app.db.write.begin().await.unwrap();
    let old = notifications::raise(
        &mut tx,
        "disk.level",
        Severity::Warning,
        &json!({}),
        None,
        true,
        &Channels {
            email: true,
            telegram: false,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let recent = raise(&app, "disk.level", Severity::Warning, json!({})).await;
    set_created(&app, old, now - day * 91).await;
    set_created(&app, recent, now - day * 89).await;
    let report = run(
        &app.db,
        &app.state.data_dirs(),
        now,
        &mut Schedule::default(),
    )
    .await;
    assert_eq!(report.notifications_removed, 1);
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM notifications")
        .fetch_all(&app.db.read)
        .await
        .unwrap();
    assert_eq!(ids, [recent]);
    assert_eq!(
        count(&app, "SELECT COUNT(*) FROM notification_deliveries").await,
        0
    );
}

/// The first bell of the page (the sidebar one).
fn bell(body: &str) -> &str {
    let start = body.find("class=\"bell").expect("bell");
    let rest = &body[start..];
    &rest[..rest.find("</a>").unwrap()]
}

#[tokio::test]
async fn bell_shows_the_unread_count() {
    let app = app_with(&[]).await;
    let body = page(&app).await;
    let b = bell(&body);
    assert!(!b.contains("bell-badge"), "{b}");
    assert!(b.contains("aria-label=\"Thông báo\""), "{b}");

    for _ in 0..3 {
        raise(&app, "theme.installed", Severity::Info, json!({})).await;
    }
    let body = page(&app).await;
    let b = bell(&body);
    assert!(b.contains(">3</span>"), "{b}");
    assert!(b.contains("aria-label=\"Thông báo, 3 chưa đọc\""), "{b}");

    for _ in 0..9 {
        raise(&app, "theme.installed", Severity::Info, json!({})).await;
    }
    let body = page(&app).await;
    let b = bell(&body);
    assert!(b.contains(">9+</span>"), "{b}");
    assert!(b.contains("12 chưa đọc"), "{b}");
}

#[tokio::test]
async fn page_lists_notifications_instead_of_coming_soon() {
    let app = app_with(&[]).await;
    raise(
        &app,
        "theme.installed",
        Severity::Info,
        json!({"name": "paper", "version": "1.2.0"}),
    )
    .await;
    let (status, _, body) = get_signed_in(
        &app,
        HOST,
        "/admin/notifications",
        &[("accept-language", b"vi")],
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        !body.contains("Sẽ có trong"),
        "coming-soon text still shown"
    );
    assert!(body.contains("paper"), "{body}");
    assert!(body.contains("90 ngày"));
    assert!(!body.contains("style="));
    // The tabs and the empty state.
    let (_, _, body) = get_signed_in(
        &app,
        HOST,
        "/admin/notifications?tab=warnings",
        &[("accept-language", b"en")],
    )
    .await;
    assert!(body.contains("aria-current=\"page\""));
    assert!(!body.contains("paper"));
    assert!(body.contains(i18n::translate(Locale::En, "notif.empty_warnings").unwrap()));
}

#[tokio::test]
async fn reading_a_disk_notice_goes_to_storage() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = raise(
        &app,
        "disk.level",
        Severity::Warning,
        json!({"level": "warning", "percent": 82, "free": 7_200_000_000_u64}),
    )
    .await;
    let (status, headers, _) = post_form_from(
        &app,
        HOST,
        &format!("/admin/notifications/{id}/read"),
        &cookie,
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(headers["location"], "/admin/storage");
    assert_eq!(
        notifications::unread_count(&app.db, &admin_reader())
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn read_all_goes_back_to_the_tab() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    raise(&app, "theme.installed", Severity::Info, json!({})).await;
    let (status, headers, _) = post_form_from(
        &app,
        HOST,
        "/admin/notifications/read-all",
        &cookie,
        &format!("_csrf={CSRF}&tab=unread"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(headers["location"], "/admin/notifications?tab=unread");
    assert_eq!(
        notifications::unread_count(&app.db, &admin_reader())
            .await
            .unwrap(),
        0
    );
}

#[test]
fn both_locales_have_every_notification_key() {
    for locale in [Locale::En, Locale::Vi] {
        for key in TEXT_KEYS {
            assert!(
                i18n::translate(locale, key).is_some(),
                "{key} missing in {}",
                locale.code()
            );
        }
        for key in ["nav.notifications_unread", "notif.empty", "notif.footer"] {
            assert!(i18n::translate(locale, key).is_some(), "{key}");
        }
    }
}

async fn page(app: &TestApp) -> String {
    let (status, _, body) = get_signed_in(app, HOST, "/admin", &[("accept-language", b"vi")]).await;
    assert_eq!(status, 200);
    body
}

// ---- Who sees which notice (roles) ----

/// The account `signed_in_as(app, role)` created.
async fn member(app: &TestApp, role: &str) -> featherpost::services::users::User {
    repo::users::find_by_username(&app.db.read, &format!("{role}@example.com"))
        .await
        .unwrap()
        .unwrap()
}

async fn admin_user(app: &TestApp) -> featherpost::services::users::User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

/// A post by `user`, scheduled and then published by the scheduler.
async fn schedule_post(app: &TestApp, user: &featherpost::services::users::User) -> i64 {
    let now: jiff::Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    let id = posts::create(&app.db, user).await.unwrap();
    let content = json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "x"}]}
    ]})
    .to_string();
    let draft = Draft {
        title: "Hẹn giờ",
        summary: "",
        slug: None,
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&app.db, user, id, &draft).await.unwrap();
    posts::schedule(
        &app.db,
        user,
        id,
        now + jiff::SignedDuration::from_secs(1),
        now,
    )
    .await
    .unwrap();
    id
}

async fn publish_due(app: &TestApp) {
    let later: jiff::Timestamp = "2026-06-01T00:00:05Z".parse().unwrap();
    posts::publish_due(&app.db, later).await.unwrap();
}

async fn ids(app: &TestApp, user: &featherpost::services::users::User) -> Vec<i64> {
    notifications::list(&app.db, user, Tab::All, 1)
        .await
        .unwrap()
        .items
        .iter()
        .map(|n| n.id)
        .collect()
}

#[tokio::test]
async fn scheduled_notice_goes_to_author_and_admins() {
    let app = app_with(&[]).await;
    signed_in_as(&app, "author").await;
    signed_in_as(&app, "editor").await;
    let author = member(&app, "author").await;
    let editor = member(&app, "editor").await;
    let admin = admin_user(&app).await;
    schedule_post(&app, &author).await;
    publish_due(&app).await;
    let user_id: Option<i64> = sqlx::query_scalar("SELECT user_id FROM notifications")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(user_id, Some(author.id));
    assert_eq!(ids(&app, &author).await.len(), 1);
    assert_eq!(ids(&app, &admin).await.len(), 1);
    assert!(ids(&app, &editor).await.is_empty());
    assert_eq!(
        notifications::unread_count(&app.db, &author).await.unwrap(),
        1
    );
    assert_eq!(
        notifications::unread_count(&app.db, &editor).await.unwrap(),
        0
    );
    // Read state is on the row: the author reading it reads it for admins.
    assert_eq!(
        notifications::mark_all_read(&app.db, &author)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        notifications::unread_count(&app.db, &admin).await.unwrap(),
        0
    );
}

#[tokio::test]
async fn system_notice_hidden_from_editor() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "editor").await;
    let editor = member(&app, "editor").await;
    let admin = admin_user(&app).await;
    let id = raise(
        &app,
        "disk.level",
        Severity::Warning,
        json!({"level": "warning", "percent": 82, "free": 7_200_000_000_u64}),
    )
    .await;
    assert!(ids(&app, &editor).await.is_empty());
    assert_eq!(ids(&app, &admin).await, [id]);
    assert_eq!(
        notifications::unread_count(&app.db, &editor).await.unwrap(),
        0
    );
    // Reading what one cannot see changes nothing.
    assert_eq!(
        notifications::mark_all_read(&app.db, &editor)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        notifications::mark_read(&app.db, &editor, id)
            .await
            .unwrap(),
        None
    );
    let (status, headers, _) = post_form_from(
        &app,
        HOST,
        &format!("/admin/notifications/{id}/read"),
        &cookie,
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(headers["location"], "/admin/notifications");
    let (status, _, _) = post_form_from(
        &app,
        HOST,
        "/admin/notifications/read-all",
        &cookie,
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        notifications::unread_count(&app.db, &admin).await.unwrap(),
        1
    );
    // No badge on the editor's bell, and the page does not list it.
    let (_, _, body) = get_with(
        &app,
        HOST,
        "/admin/notifications",
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert!(!bell(&body).contains("bell-badge"), "{body}");
    assert!(!body.contains("82%"), "{body}");
}

#[tokio::test]
async fn locked_author_notice_goes_to_admins_only() {
    let app = app_with(&[]).await;
    signed_in_as(&app, "author").await;
    let author = member(&app, "author").await;
    let admin = admin_user(&app).await;
    schedule_post(&app, &author).await;
    repo::users::set_disabled(&app.db.write, author.id, true)
        .await
        .unwrap();
    publish_due(&app).await;
    let user_id: Option<i64> = sqlx::query_scalar("SELECT user_id FROM notifications")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(user_id, None);
    assert_eq!(ids(&app, &admin).await.len(), 1);
    assert!(ids(&app, &author).await.is_empty());
}

#[tokio::test]
async fn page_says_where_each_notice_went() {
    let app = app_with(&[]).await;
    raise(&app, "theme.installed", Severity::Info, json!({})).await;
    let sent = raise(
        &app,
        "update.available",
        Severity::Info,
        json!({"version": "9.9.9"}),
    )
    .await;
    for (channel, status) in [("email", "sent"), ("telegram", "failed")] {
        sqlx::query(
            "INSERT INTO notification_deliveries (notification_id, channel, status) VALUES (?, ?, ?)",
        )
        .bind(sent)
        .bind(channel)
        .bind(status)
        .execute(&app.db.write)
        .await
        .unwrap();
    }
    let (status, _, body) = get_signed_in(&app, HOST, "/admin/notifications", &[]).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("In the admin only"), "{body}");
    assert!(body.contains("Sent by email · Telegram failed"), "{body}");
}
