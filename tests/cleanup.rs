//! The cleanup tools "Unused images", "Empty trash" and "Orphan files":
//! what each lists, and that a run checks every item again before acting.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::cleanup::{self, Outcome, Tool};
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

const HOST: &str = "localhost";
const VI: &[(&str, &[u8])] = &[("accept-language", b"vi")];

async fn admin(app: &TestApp) -> User {
    signed_in(app).await;
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn count(app: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

async fn exec(app: &TestApp, sql: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .execute(&app.db.write)
        .await
        .unwrap();
}

/// The hash of test image `n`.
fn sha(n: u8) -> String {
    format!("{n:02x}{}", "0".repeat(62))
}

/// A media row `n` of 1,000 bytes created `hours` ago, with its original
/// and one variant on disk; returns its ID and stored path.
async fn image(app: &TestApp, n: u8, hours: i64) -> (i64, String) {
    let sha = sha(n);
    let path = format!("{}/{sha}.png", &sha[..2]);
    let id = sqlx::query_scalar(
        "INSERT INTO media (sha256, path, mime, size_bytes, width, height, original_name, \
         variants, clean, created_at) \
         VALUES (?, ?, 'image/png', 1000, 10, 10, ?, '[{\"w\":640,\"h\":10,\"bytes\":200}]', 1, \
         strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?)) RETURNING id",
    )
    .bind(&sha)
    .bind(&path)
    .bind(format!("image-{n}.png"))
    .bind(format!("-{hours} hours"))
    .fetch_one(&app.db.write)
    .await
    .unwrap();
    let dir = media_dir(app).join(&sha[..2]);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{sha}.png")), vec![0u8; 1000]).unwrap();
    std::fs::write(dir.join(format!("{sha}-640.webp")), vec![0u8; 200]).unwrap();
    (id, path)
}

fn media_dir(app: &TestApp) -> PathBuf {
    data_dir(app).join("media")
}

fn pages_dir(app: &TestApp) -> PathBuf {
    data_dir(app).join("pages")
}

/// A text post titled `title` showing the image at `path`.
async fn post_using(app: &TestApp, title: &str, path: &str) -> i64 {
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "image", "attrs": {"src": format!("/media/{path}"), "alt": ""}}
    ]})
    .to_string();
    posts::create_with(
        &app.db,
        &admin(app).await,
        &Draft {
            title,
            summary: "",
            slug: None,
            content_json: &content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap()
}

fn keys(preview: &cleanup::Preview) -> Vec<&str> {
    preview.items.iter().map(|i| i.key.as_str()).collect()
}

/// Set the modification time of `path` (file or folder) to `ago` before now.
fn age(path: &Path, ago: Duration) {
    let file = std::fs::File::open(path).unwrap();
    file.set_modified(SystemTime::now() - ago).unwrap();
}

const HOUR: Duration = Duration::from_secs(3600);

async fn run(app: &TestApp, id: i64) -> (String, i64, i64, i64) {
    featherpost::jobs::cleanup::run_pending(&app.state)
        .await
        .unwrap();
    sqlx::query_as("SELECT status, done, skipped, freed_bytes FROM cleanup_runs WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

// ---- Unused images ----

#[tokio::test]
async fn unused_images_are_only_old_images_no_post_uses() {
    let app = app_with(&[]).await;
    let (fresh, _) = image(&app, 1, 2).await;
    let (old, _) = image(&app, 2, 25).await;
    let (_, trashed_path) = image(&app, 3, 25).await;
    let (cover, _) = image(&app, 4, 25).await;

    let in_trash = post_using(&app, "Trashed", &trashed_path).await;
    posts::trash(&app.db, &admin(&app).await, in_trash)
        .await
        .unwrap();
    // A cover only: no `post_media` row names it.
    let other = posts::create(&app.db, &admin(&app).await).await.unwrap();
    sqlx::query("UPDATE posts SET cover_media_id = ? WHERE id = ?")
        .bind(cover)
        .bind(other)
        .execute(&app.db.write)
        .await
        .unwrap();

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::UnusedImages)
        .await
        .unwrap();
    assert_eq!(keys(&preview), [old.to_string().as_str()]);
    assert!(!keys(&preview).contains(&fresh.to_string().as_str()));
    let item = &preview.items[0];
    assert_eq!(item.bytes, 1200);
    assert!(item.ticked && item.tickable);
    assert_eq!(item.label, "image-2.png");
    assert_eq!(
        cleanup::estimate(&app.state, Tool::UnusedImages)
            .await
            .unwrap(),
        1200
    );

    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage/unused-images", VI).await;
    assert_eq!(status, 200);
    assert!(
        body.contains(&format!("name=\"item\" value=\"{old}\"")),
        "{body}"
    );
    assert!(!body.contains("style="));
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage", VI).await;
    assert!(body.contains("/admin/storage/unused-images"), "{body}");
}

#[tokio::test]
async fn an_unused_image_is_deleted_with_its_files_and_one_audit() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let (id, path) = image(&app, 5, 30).await;
    let run_id = cleanup::start(&app.state, &user, Tool::UnusedImages, vec![id.to_string()])
        .await
        .unwrap();
    let (status, done, skipped, freed) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 1, 0));
    assert_eq!(freed, 1200);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM media").await, 0);
    assert!(!media_dir(&app).join(&path).exists());
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'storage.unused_images'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'media.delete'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn an_image_used_after_the_preview_is_skipped_and_kept() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let (id, path) = image(&app, 6, 30).await;
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::UnusedImages)
        .await
        .unwrap();
    assert_eq!(keys(&preview), [id.to_string().as_str()]);
    let run_id = cleanup::start(&app.state, &user, Tool::UnusedImages, vec![id.to_string()])
        .await
        .unwrap();
    // The editor saves a post using it before the runner gets to it.
    post_using(&app, "Now uses it", &path).await;

    let (status, done, skipped, freed) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped, freed), ("done", 0, 1, 0));
    assert_eq!(count(&app, "SELECT COUNT(*) FROM media").await, 1);
    assert!(media_dir(&app).join(&path).exists());
}

// ---- Empty trash ----

/// A trashed text post titled `title`, trashed `days` ago.
async fn trashed(app: &TestApp, title: &str, days: i64) -> i64 {
    let user = admin(app).await;
    let id = posts::create_with(
        &app.db,
        &user,
        &Draft {
            title,
            summary: "",
            slug: None,
            content_json: r#"{"type":"doc","content":[{"type":"paragraph"}]}"#,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::trash(&app.db, &user, id).await.unwrap();
    exec(
        app,
        &format!(
            "UPDATE posts SET deleted_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-{days} days') \
             WHERE id = {id}"
        ),
    )
    .await;
    id
}

#[tokio::test]
async fn the_trash_preview_ticks_posts_trashed_over_30_days_ago() {
    let app = app_with(&[]).await;
    let old = trashed(&app, "Old", 31).await;
    let recent = trashed(&app, "Recent", 3).await;
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Trash)
        .await
        .unwrap();
    let find = |id: i64| {
        preview
            .items
            .iter()
            .find(|i| i.key == id.to_string())
            .unwrap()
    };
    assert!(find(old).ticked);
    assert!(!find(recent).ticked);
    assert!(find(old).tickable && find(recent).tickable);
    assert_eq!(find(old).label, "Old");
    assert!(find(old).when.is_some());

    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage/trash", VI).await;
    assert_eq!(status, 200);
    assert!(
        body.contains(&format!("name=\"item\" value=\"{old}\" checked")),
        "{body}"
    );
    assert!(
        body.contains(&format!("name=\"item\" value=\"{recent}\">")),
        "{body}"
    );
    assert!(body.contains("<time"), "{body}");
    assert!(!body.contains("style="));
}

#[tokio::test]
async fn the_trash_size_counts_images_only_that_post_uses_covers_included() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let (_, own) = image(&app, 7, 30).await;
    let (_, shared) = image(&app, 8, 30).await;
    let (cover, _) = image(&app, 9, 30).await;
    let post = post_using(&app, "Mine", &own).await;
    // The shared image is also in a live post: not counted.
    post_using(&app, "Live", &shared).await;
    exec(
        &app,
        &format!(
            "INSERT INTO post_media (post_id, media_id) SELECT {post}, id FROM media WHERE path = '{shared}'"
        ),
    )
    .await;
    // A cover only (no `post_media` row).
    exec(
        &app,
        &format!("UPDATE posts SET cover_media_id = {cover} WHERE id = {post}"),
    )
    .await;
    posts::trash(&app.db, &user, post).await.unwrap();

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Trash)
        .await
        .unwrap();
    assert_eq!(preview.items.len(), 1);
    assert_eq!(preview.items[0].bytes, 2400);
    assert_eq!(
        cleanup::estimate(&app.state, Tool::Trash).await.unwrap(),
        2400
    );

    // The storage snapshot counts the cover-only image as trash too.
    let paths = repo::media::trashed_only_paths(&app.db.read).await.unwrap();
    assert_eq!(paths.len(), 2, "{paths:?}");

    // Emptying frees both, cover included.
    let run_id = cleanup::start(&app.state, &user, Tool::Trash, vec![post.to_string()])
        .await
        .unwrap();
    let (status, done, _, freed) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done), ("done", 1));
    assert_eq!(freed, 2400);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM media").await, 1);
}

#[tokio::test]
async fn purging_a_post_keeps_an_image_another_post_has_as_cover() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let (shared, path) = image(&app, 10, 30).await;
    let post = post_using(&app, "Trashed", &path).await;
    // Another post shows it as its cover only (no `post_media` row).
    let other = posts::create(&app.db, &user).await.unwrap();
    exec(
        &app,
        &format!("UPDATE posts SET cover_media_id = {shared} WHERE id = {other}"),
    )
    .await;
    posts::trash(&app.db, &user, post).await.unwrap();
    posts::purge(&app.db, &pages_dir(&app), &media_dir(&app), &user, post)
        .await
        .unwrap();
    assert!(
        repo::posts::find(&app.db.read, post)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(count(&app, "SELECT COUNT(*) FROM media").await, 1);
    assert!(media_dir(&app).join(&path).exists());
}

#[tokio::test]
async fn a_post_restored_before_the_run_is_skipped_and_intact() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let id = trashed(&app, "Restored", 40).await;
    let run_id = cleanup::start(&app.state, &user, Tool::Trash, vec![id.to_string()])
        .await
        .unwrap();
    posts::restore(&app.db, &user, id).await.unwrap();
    let (status, done, skipped, _) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 0, 1));
    let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
    assert!(post.deleted_at.is_none());
    assert_eq!(post.title, "Restored");
}

#[tokio::test]
async fn emptying_the_trash_purges_with_post_purged_and_one_storage_trash() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let a = trashed(&app, "A", 40).await;
    let b = trashed(&app, "B", 50).await;
    let run_id = cleanup::start(
        &app.state,
        &user,
        Tool::Trash,
        vec![a.to_string(), b.to_string()],
    )
    .await
    .unwrap();
    let (status, done, _, _) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done), ("done", 2));
    assert_eq!(count(&app, "SELECT COUNT(*) FROM posts").await, 0);
    let purged: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT user_id FROM audit_log WHERE action = 'post.purged'")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(purged, [Some(user.id), Some(user.id)]);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'storage.trash'"
        )
        .await,
        1
    );
}

// ---- Orphan files ----

#[tokio::test]
async fn orphans_are_old_unnamed_files_and_folders() {
    let app = app_with(&[]).await;
    let media = media_dir(&app);
    let pages = pages_dir(&app);
    std::fs::create_dir_all(media.join("ab")).unwrap();
    std::fs::write(media.join("ab/x.webp"), b"orphan").unwrap();
    age(&media.join("ab/x.webp"), 2 * HOUR);
    std::fs::write(media.join("ab/y.webp"), b"fresh").unwrap();
    age(&media.join("ab/y.webp"), Duration::from_secs(600));

    // A row's original and variant, old: not orphans.
    let (_, path) = image(&app, 0xab, 30).await;
    let sha = sha(0xab);
    age(&media.join(&path), 2 * HOUR);
    age(&media.join(format!("ab/{sha}-640.webp")), 2 * HOUR);
    // A variant of a width never made, of an existing row: kept too.
    std::fs::write(media.join(format!("ab/{sha}-1280.webp")), b"v").unwrap();
    age(&media.join(format!("ab/{sha}-1280.webp")), 2 * HOUR);

    // A pages folder without a post, and a temporary folder.
    std::fs::create_dir_all(pages.join("999/v1")).unwrap();
    std::fs::write(pages.join("999/v1/index.html"), b"<p>gone</p>").unwrap();
    age(&pages.join("999"), 2 * HOUR);
    std::fs::create_dir_all(pages.join(".tmp-abc")).unwrap();
    age(&pages.join(".tmp-abc"), 2 * HOUR);

    // An HTML post with version 1 stored and a stray v2 folder.
    let user = admin(&app).await;
    let post = repo::posts::insert_html(&app.db.write, user.id)
        .await
        .unwrap();
    exec(
        &app,
        &format!(
            "INSERT INTO html_page_versions (post_id, version, entry_file, file_count, size_bytes, sha256) \
             VALUES ({post}, 1, 'index.html', 1, 5, 'x')"
        ),
    )
    .await;
    std::fs::create_dir_all(pages.join(format!("{post}/v1"))).unwrap();
    std::fs::create_dir_all(pages.join(format!("{post}/v2"))).unwrap();
    std::fs::write(pages.join(format!("{post}/v2/a.html")), b"stray").unwrap();
    age(&pages.join(format!("{post}/v1")), 2 * HOUR);
    age(&pages.join(format!("{post}/v2")), 2 * HOUR);
    age(&pages.join(post.to_string()), 2 * HOUR);

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Orphans)
        .await
        .unwrap();
    let mut listed = keys(&preview);
    listed.sort_unstable();
    let stray = format!("pages/{post}/v2");
    let mut expected = vec![
        "media/ab/x.webp",
        "pages/.tmp-abc",
        "pages/999",
        stray.as_str(),
    ];
    expected.sort_unstable();
    assert_eq!(listed, expected);
    // The Storage page's estimate comes from the last measurement, not a
    // walk on every load: nothing before the first one...
    assert_eq!(
        cleanup::estimate(&app.state, Tool::Orphans).await.unwrap(),
        0
    );
    featherpost::jobs::storage::tick(&app.state).await.unwrap();
    let total = cleanup::estimate(&app.state, Tool::Orphans).await.unwrap();
    assert_eq!(total, preview.total_bytes);
    assert_eq!(total, 6 + 11 + 5);
    let parts = featherpost::services::storage::StorageSource::storage_parts(&app.state);
    let snap = featherpost::services::storage::cached(&parts)
        .await
        .unwrap();
    let orphans = snap.orphans.unwrap();
    assert_eq!((orphans.count, orphans.bytes), (4, 6 + 11 + 5));
    // ...and a new orphan shows only after the next one.
    std::fs::write(media.join("ab/z.webp"), b"1234567").unwrap();
    age(&media.join("ab/z.webp"), 2 * HOUR);
    assert_eq!(
        cleanup::estimate(&app.state, Tool::Orphans).await.unwrap(),
        total
    );
    std::fs::remove_file(media.join("ab/z.webp")).unwrap();

    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage/orphans", VI).await;
    assert_eq!(status, 200);
    // The template escapes `/`; the browser posts it back decoded.
    assert!(
        body.contains("value=\"media&#x2f;ab&#x2f;x.webp\""),
        "{body}"
    );

    let run_id = cleanup::start(
        &app.state,
        &user,
        Tool::Orphans,
        listed.iter().map(|k| k.to_string()).collect(),
    )
    .await
    .unwrap();
    let (status, done, skipped, freed) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 4, 0));
    assert_eq!(freed, 22);
    assert!(!media.join("ab/x.webp").exists());
    assert!(!pages.join("999").exists());
    assert!(!pages.join(&stray[6..]).exists());
    assert!(media.join("ab/y.webp").exists());
    assert!(media.join(&path).exists());
    assert!(pages.join(format!("{post}/v1")).exists());
}

#[tokio::test]
async fn theme_folders_without_a_row_are_orphans() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let themes = data_dir(&app).join("themes");
    let folder = |rel: &str| {
        let path = themes.join(rel);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("theme.toml"), b"12345").unwrap();
        age(&path, 2 * HOUR);
        path
    };
    // Installed: kept. A version of an installed name with no row (an
    // install cut off), a name with no row at all, a fresh one, a stray
    // file and a folder whose name is not a theme name.
    folder("paper/1.0.0");
    folder("paper/1.1.0");
    folder("gone/2.0.0");
    age(&themes.join("gone"), 2 * HOUR);
    folder("paper/1.2.0");
    age(&themes.join("paper/1.2.0"), Duration::from_secs(60));
    folder("Not-A-Name/1.0.0");
    exec(
        &app,
        "INSERT INTO themes (name, version, size_bytes, file_count, sha256) \
         VALUES ('paper', '1.0.0', 5, 1, 'x')",
    )
    .await;

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Orphans)
        .await
        .unwrap();
    let mut listed = keys(&preview);
    listed.sort_unstable();
    assert_eq!(listed, ["themes/gone", "themes/paper/1.1.0"]);

    let run_id = cleanup::start(
        &app.state,
        &user,
        Tool::Orphans,
        vec!["themes/gone".into(), "themes/paper/1.1.0".into()],
    )
    .await
    .unwrap();
    let (status, done, skipped, freed) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped, freed), ("done", 2, 0, 10));
    assert!(!themes.join("gone").exists());
    assert!(!themes.join("paper/1.1.0").exists());
    assert!(themes.join("paper/1.0.0/theme.toml").exists());
    assert!(themes.join("paper/1.2.0").exists());
}

#[tokio::test]
async fn an_orphan_that_turns_out_used_is_skipped() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let pages = pages_dir(&app);
    std::fs::create_dir_all(pages.join("12345")).unwrap();
    age(&pages.join("12345"), 2 * HOUR);
    std::fs::create_dir_all(media_dir(&app).join("cd")).unwrap();
    let fresh = media_dir(&app).join("cd/fresh.png");
    std::fs::write(&fresh, b"x").unwrap();
    let run_id = cleanup::start(
        &app.state,
        &user,
        Tool::Orphans,
        vec!["pages/12345".into(), "media/cd/fresh.png".into()],
    )
    .await
    .unwrap();
    // The folder's post appears before the run (as an HTML post).
    exec(
        &app,
        &format!(
            "INSERT INTO posts (id, kind, author_id) VALUES (12345, 'html', {})",
            user.id
        ),
    )
    .await;
    let (status, done, skipped, _) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 0, 2));
    assert!(pages.join("12345").exists());
    assert!(fresh.exists());
}

#[tokio::test]
async fn a_forged_orphan_key_is_refused_and_nothing_is_deleted() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let db_file = app.state.cfg.database_path.clone();
    let secret = data_dir(&app).join("secret.txt");
    std::fs::write(&secret, b"keep").unwrap();
    age(&secret, 2 * HOUR);
    for key in [
        "../db.sqlite",
        "media/../secret.txt",
        "pages/../../secret.txt",
        "secret.txt",
        "/etc/passwd",
        "media/ab/../../secret.txt",
        "media",
        "pages/",
    ] {
        let started = cleanup::start(&app.state, &user, Tool::Orphans, vec![key.to_string()]).await;
        assert!(
            matches!(
                started,
                Err(ServiceError::InvalidInput("storage.items_invalid"))
            ),
            "{key}: {started:?}"
        );
        let outcome = cleanup::run_one(&app.state, Tool::Orphans, key, Some(user.id))
            .await
            .unwrap();
        assert_eq!(outcome, Outcome::Skipped, "{key}");
    }
    assert!(db_file.exists());
    assert!(secret.exists());
    assert_eq!(count(&app, "SELECT COUNT(*) FROM cleanup_runs").await, 0);

    let cookie = signed_in(&app).await;
    let (status, _, _) = post_form_from(
        &app,
        HOST,
        "/admin/storage/orphans",
        &cookie,
        &format!("_csrf={CSRF}&item=..%2Fdb.sqlite"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 422);
    assert!(db_file.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn orphans_never_follow_links() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let outside = data_dir(&app).join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("f.png"), b"keep").unwrap();
    age(&outside.join("f.png"), 2 * HOUR);
    std::fs::create_dir_all(media_dir(&app)).unwrap();
    std::os::unix::fs::symlink(&outside, media_dir(&app).join("ef")).unwrap();
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Orphans)
        .await
        .unwrap();
    assert!(preview.items.is_empty(), "{:?}", keys(&preview));
    let outcome = cleanup::run_one(&app.state, Tool::Orphans, "media/ef/f.png", Some(user.id))
        .await
        .unwrap();
    assert_eq!(outcome, Outcome::Skipped);
    assert!(outside.join("f.png").exists());
}

// ---- Old revisions ----

/// Add manual revision `title` to text post `post` with `content` (TipTap
/// JSON); returns its ID.
async fn revision(app: &TestApp, post: i64, title: &str, content: &str) -> i64 {
    let user = admin(app).await;
    repo::revisions::insert(
        &app.db.write,
        &repo::revisions::NewRevision {
            post_id: post,
            title,
            content_json: content,
            body_html: "<p>old text</p>",
            body_text: "old text",
            fonts_used: "[]",
            word_count: 2,
            outline_json: "[]",
            author_id: user.id,
        },
    )
    .await
    .unwrap()
}

const EMPTY_DOC: &str = r#"{"type":"doc","content":[]}"#;

/// The manual revision IDs of `post`, oldest first.
async fn manual_ids(app: &TestApp, post: i64) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT id FROM post_revisions WHERE post_id = ? AND is_autosave = 0 ORDER BY id",
    )
    .bind(post)
    .fetch_all(&app.db.read)
    .await
    .unwrap()
}

#[tokio::test]
async fn old_revisions_keep_the_ten_newest_the_current_and_the_autosave() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    // The first revision is the only one showing image 1.
    let (only_old, old_path) = image(&app, 1, 25).await;
    let (cover, _) = image(&app, 2, 25).await;
    let post = post_using(&app, "Long history", &old_path).await;
    posts::set_cover(&app.db, &user, post, Some(cover))
        .await
        .unwrap();
    for n in 2..=15 {
        revision(&app, post, &format!("Rev {n}"), EMPTY_DOC).await;
    }
    let ids = manual_ids(&app, post).await;
    assert_eq!(ids.len(), 15);
    // The current revision is the third oldest.
    exec(
        &app,
        &format!(
            "UPDATE posts SET current_revision_id = {} WHERE id = {post}",
            ids[2]
        ),
    )
    .await;
    let autosave = repo::revisions::upsert_autosave(
        &app.db.write,
        &repo::revisions::NewRevision {
            post_id: post,
            title: "Autosave",
            content_json: EMPTY_DOC,
            body_html: "",
            body_text: "",
            fonts_used: "[]",
            word_count: 0,
            outline_json: "[]",
            author_id: user.id,
        },
    )
    .await
    .unwrap()
    .0;
    // A post with exactly 10 manual revisions has nothing to prune.
    let short = posts::create(&app.db, &user).await.unwrap();
    for n in 2..=10 {
        revision(&app, short, &format!("Short {n}"), EMPTY_DOC).await;
    }
    assert_eq!(manual_ids(&app, short).await.len(), 10);

    let pruned = [ids[0], ids[1], ids[3], ids[4]];
    let expected_bytes = count(
        &app,
        &format!(
            "SELECT SUM(length(CAST(content_json AS BLOB)) + length(CAST(body_html AS BLOB)) \
             + length(CAST(body_text AS BLOB))) FROM post_revisions WHERE id IN ({}, {}, {}, {})",
            pruned[0], pruned[1], pruned[2], pruned[3]
        ),
    )
    .await;

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Revisions)
        .await
        .unwrap();
    assert_eq!(keys(&preview), [post.to_string().as_str()]);
    let item = &preview.items[0];
    assert_eq!(item.label, "Long history");
    assert_eq!(item.note.as_deref(), Some("storage.revisions_note"));
    assert_eq!(item.count, Some(4));
    assert_eq!(item.bytes, expected_bytes as u64);
    assert!(item.ticked && item.tickable);
    let estimate = cleanup::estimate(&app.state, Tool::Revisions)
        .await
        .unwrap();
    assert_eq!(estimate, preview.total_bytes);
    assert_eq!(estimate, expected_bytes as u64);

    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage/revisions", VI).await;
    assert_eq!(status, 200);
    assert!(body.contains("4 bản sửa"), "{body}");
    assert!(body.contains("Xóa bản cũ của 1 bài"), "{body}");

    let run_id = cleanup::start(&app.state, &user, Tool::Revisions, vec![post.to_string()])
        .await
        .unwrap();
    let (status, done, skipped, freed) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 1, 0));
    assert_eq!(freed, expected_bytes);

    let left = manual_ids(&app, post).await;
    assert_eq!(left.len(), 11);
    assert!(left.contains(&ids[2]), "the current revision stays");
    assert_eq!(left[1..], ids[5..]);
    assert!(
        repo::revisions::find(&app.db.read, autosave)
            .await
            .unwrap()
            .is_some(),
        "the autosave stays"
    );
    assert_eq!(manual_ids(&app, short).await.len(), 10);

    // Image 1 lost its reference and is offered as unused; the cover kept its.
    let refs: Vec<i64> = sqlx::query_scalar("SELECT media_id FROM post_media WHERE post_id = ?")
        .bind(post)
        .fetch_all(&app.db.read)
        .await
        .unwrap();
    assert_eq!(refs, [cover]);
    let unused = cleanup::preview(&app.state, &admin_reader(), Tool::UnusedImages)
        .await
        .unwrap();
    assert_eq!(keys(&unused), [only_old.to_string().as_str()]);
    assert!(
        media_dir(&app).join(&old_path).exists(),
        "freed, not deleted"
    );

    // One audit entry; nothing is left to prune.
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'storage.revisions'"
        )
        .await,
        1
    );
    let again = cleanup::preview(&app.state, &admin_reader(), Tool::Revisions)
        .await
        .unwrap();
    assert!(again.items.is_empty());
    assert_eq!(
        cleanup::estimate(&app.state, Tool::Revisions)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn a_post_with_nothing_left_to_prune_is_skipped() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let post = posts::create(&app.db, &user).await.unwrap();
    for n in 2..=12 {
        revision(&app, post, &format!("Rev {n}"), EMPTY_DOC).await;
    }
    let trashed_post = posts::create(&app.db, &user).await.unwrap();
    for n in 2..=12 {
        revision(&app, trashed_post, &format!("Rev {n}"), EMPTY_DOC).await;
    }
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Revisions)
        .await
        .unwrap();
    assert_eq!(preview.items.len(), 2);
    let run_id = cleanup::start(
        &app.state,
        &user,
        Tool::Revisions,
        vec![post.to_string(), trashed_post.to_string(), "nope".into()],
    )
    .await
    .unwrap();
    // Between the preview and the run: the oldest revision becomes current
    // and the second oldest is gone, so the 11 left all stay.
    let ids = manual_ids(&app, post).await;
    exec(
        &app,
        &format!(
            "UPDATE posts SET current_revision_id = {} WHERE id = {post}",
            ids[0]
        ),
    )
    .await;
    exec(
        &app,
        &format!("DELETE FROM post_revisions WHERE id = {}", ids[1]),
    )
    .await;
    // A trashed post is left to the trash tool.
    posts::trash(&app.db, &user, trashed_post).await.unwrap();
    let (status, done, skipped, _) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 0, 3));
    assert_eq!(manual_ids(&app, post).await.len(), 11);
    assert_eq!(manual_ids(&app, trashed_post).await.len(), 12);
}

#[tokio::test]
async fn old_html_versions_go_with_their_folders_and_the_live_page_stays() {
    use bytes::Bytes;
    use featherpost::services::{html_posts, staging};

    let app = app_with(&[
        ("DEPLOY_MODE", "single"),
        ("PUBLIC_HOST", "blog.example.com"),
    ])
    .await;
    let user = admin(&app).await;
    let page = |n: u32| {
        Bytes::from(format!(
            "<!doctype html><html><head><title>Live page</title></head>\
             <body><p>Version {n} words here</p></body></html>"
        ))
    };
    let id = html_posts::create(
        &app.state.html_parts(),
        &user,
        "live.html",
        page(1),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    for n in 2..=12 {
        html_posts::add_version(
            &app.state.html_parts(),
            &user,
            id,
            "live.html",
            page(n),
            staging::upload_permit().await,
        )
        .await
        .unwrap();
    }
    html_posts::rollback(&app.state.html_parts(), &user, id, 1)
        .await
        .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    let v2: i64 = count(
        &app,
        &format!("SELECT size_bytes FROM html_page_versions WHERE post_id = {id} AND version = 2"),
    )
    .await;

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Revisions)
        .await
        .unwrap();
    assert_eq!(keys(&preview), [id.to_string().as_str()]);
    let item = &preview.items[0];
    // One version: "1 version".
    assert_eq!(item.note.as_deref(), Some("storage.versions_note_one"));
    assert_eq!(item.count, Some(1));
    assert_eq!(item.bytes, v2 as u64);
    let (_, _, body) =
        get_signed_in(&app, "blog.example.com", "/admin/storage/revisions", VI).await;
    assert!(body.contains("1 phiên bản"), "{body}");

    let run_id = cleanup::start(&app.state, &user, Tool::Revisions, vec![id.to_string()])
        .await
        .unwrap();
    let (status, done, _, freed) = run(&app, run_id).await;
    assert_eq!((status.as_str(), done, freed), ("done", 1, v2));
    let versions: Vec<i64> = sqlx::query_scalar(
        "SELECT version FROM html_page_versions WHERE post_id = ? ORDER BY version",
    )
    .bind(id)
    .fetch_all(&app.db.read)
    .await
    .unwrap();
    assert_eq!(versions, [1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    let dir = pages_dir(&app).join(id.to_string());
    assert!(
        !dir.join("v2").exists(),
        "the pruned version's folder is gone"
    );
    for v in [1, 3, 12] {
        assert!(dir.join(format!("v{v}")).exists(), "v{v}");
    }

    // The live page still renders, from version 1.
    let post_page = get(&app, "blog.example.com", "/posts/live-page").await;
    assert_eq!(post_page.0, 200, "{}", post_page.2);
    assert!(post_page.2.contains(&format!("/p/{id}/v1/index.html")));
    let framed = get(&app, "blog.example.com", &format!("/p/{id}/v1/index.html")).await;
    assert_eq!(framed.0, 200);
    assert!(framed.2.contains("Version 1 words"));
}

/// The About page is pruned like any post: its current content, its place
/// and the time its content changed (what the PDF is compared with) stay.
#[tokio::test]
async fn old_revisions_of_the_about_page_go_and_the_page_stays() {
    use bytes::Bytes;
    use featherpost::services::{html_posts, staging};

    for kind in ["text", "html"] {
        let app = app_with(&[]).await;
        let id = about_post(&app, kind, true).await;
        let user = admin(&app).await;
        for n in 2..=12 {
            if kind == "text" {
                revision(&app, id, &format!("Rev {n}"), EMPTY_DOC).await;
                continue;
            }
            html_posts::add_version(
                &app.state.html_parts(),
                &user,
                id,
                "cv.html",
                Bytes::from(format!("<html><body><p>Version {n}</p></body></html>")),
                staging::upload_permit().await,
            )
            .await
            .unwrap();
        }
        exec(
            &app,
            "UPDATE about_page SET content_changed_at = '2026-02-02T00:00:00.000Z'",
        )
        .await;
        app.state.pages.clear();
        let before = repo::about::find_post(&app.db.read).await.unwrap().unwrap();
        let state = repo::about::get(&app.db.read).await.unwrap();

        let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Revisions)
            .await
            .unwrap();
        assert_eq!(keys(&preview), [id.to_string().as_str()], "{kind}");
        assert_eq!(preview.items[0].label, ABOUT_TITLE);
        // Text: the first revision is the current one, so it stays beside
        // the ten newest. HTML: the newest version is the current one.
        let (pruned, left) = if kind == "text" { (1, 11) } else { (2, 10) };
        assert_eq!(preview.items[0].count, Some(pruned), "{kind}");

        let run_id = cleanup::start(&app.state, &user, Tool::Revisions, vec![id.to_string()])
            .await
            .unwrap();
        let (status, done, skipped, _) = run(&app, run_id).await;
        assert_eq!((status.as_str(), done, skipped), ("done", 1, 0), "{kind}");

        let table = if kind == "text" {
            "post_revisions"
        } else {
            "html_page_versions"
        };
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE post_id = {id}");
        assert_eq!(count(&app, &sql).await, left, "{kind}");
        let after = repo::about::find_post(&app.db.read).await.unwrap().unwrap();
        assert_eq!(format!("{after:?}"), format!("{before:?}"));
        let after = repo::about::get(&app.db.read).await.unwrap();
        assert_eq!(format!("{after:?}"), format!("{state:?}"));
        let (status, _, body) = get(&app, HOST, "/about").await;
        assert_eq!(status, 200, "{body}");
        if kind == "text" {
            assert!(body.contains("<p>zebra</p>"), "{body}");
        } else {
            let address = format!("/p/{id}/v12/index.html");
            assert!(body.contains(&address), "{body}");
            let (status, _, framed) = get(&app, HOST, &address).await;
            assert_eq!(status, 200);
            assert!(framed.contains("Version 12"), "{framed}");
        }
    }
}

/// The bytes of the regular files below `dir`.
fn tree_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let meta = entry.metadata().unwrap();
        if meta.is_dir() {
            total += tree_bytes(&entry.path());
        } else if meta.is_file() {
            total += meta.len();
        }
    }
    total
}

#[tokio::test]
async fn the_old_revisions_part_is_the_estimate_carved_out_of_html_and_database() {
    use bytes::Bytes;
    use featherpost::services::storage::{self, DiskUsage};
    use featherpost::services::{html_posts, staging};

    let app = app_with(&[]).await;
    let user = admin(&app).await;
    // A text post with 2 old revisions.
    let post = posts::create(&app.db, &user).await.unwrap();
    for n in 2..=12 {
        revision(&app, post, &format!("Rev {n}"), EMPTY_DOC).await;
    }
    // An HTML post with 1 old version.
    let page = |n: u32| Bytes::from(format!("<html><body><p>Page {n}</p></body></html>"));
    let html = html_posts::create(
        &app.state.html_parts(),
        &user,
        "page.html",
        page(1),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    for n in 2..=11 {
        html_posts::add_version(
            &app.state.html_parts(),
            &user,
            html,
            "page.html",
            page(n),
            staging::upload_permit().await,
        )
        .await
        .unwrap();
    }
    let old_version = count(
        &app,
        &format!(
            "SELECT size_bytes FROM html_page_versions WHERE post_id = {html} AND version = 1"
        ),
    )
    .await as u64;
    assert!(old_version > 0);
    let estimate = cleanup::estimate(&app.state, Tool::Revisions)
        .await
        .unwrap();
    assert!(estimate > old_version, "text and a version");

    // A disk far larger than the blog: nothing is floored.
    *app.state.disk_probe.write().unwrap() =
        Some(DiskUsage::new(1_000_000_000_000, 900_000_000_000));
    let snap = storage::measure(&app.state.storage_parts()).await.unwrap();
    let parts = snap.parts.unwrap();
    assert_eq!(parts.revisions, estimate);
    // The old version's folder counts in `revisions`, not in `html`.
    assert_eq!(parts.html + old_version, tree_bytes(&pages_dir(&app)));
    assert!(parts.database > 0);
    let sum =
        parts.images + parts.html + parts.trash + parts.revisions + parts.database + parts.other;
    assert_eq!(sum, snap.disk.used);
    assert!(parts.other > 0);
}
