//! The Storage page, the cleanup runner, and the tools "Largest files" and
//! "Compact the database".

mod common;

use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::cleanup::{self, Tool};
use featherpost::services::storage::DiskUsage;

const HOST: &str = "localhost";
const VI: &[(&str, &[u8])] = &[("accept-language", b"vi")];

async fn admin(app: &TestApp) -> featherpost::services::users::User {
    signed_in(app).await;
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

fn probe(app: &TestApp, total: u64, free: u64) {
    *app.state.disk_probe.write().unwrap() = Some(DiskUsage::new(total, free));
}

async fn count(app: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

/// A media row of `bytes` named `name` (no file: the tools read the rows).
async fn media_row(app: &TestApp, n: u8, name: &str, bytes: i64) -> i64 {
    let sha = format!("{:02x}{}", n, "0".repeat(62));
    let path = format!("{}/{sha}.png", &sha[..2]);
    sqlx::query_scalar(
        "INSERT INTO media (sha256, path, mime, size_bytes, width, height, original_name, variants, clean) \
         VALUES (?, ?, 'image/png', ?, 10, 10, ?, '[]', 1) RETURNING id",
    )
    .bind(&sha)
    .bind(&path)
    .bind(bytes)
    .bind(name)
    .fetch_one(&app.db.write)
    .await
    .unwrap()
}

/// Make free pages inside the database: fill a table, then drop it.
async fn make_free_pages(app: &TestApp) {
    for sql in [
        "CREATE TABLE junk (x BLOB)",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000) \
         INSERT INTO junk SELECT randomblob(2000) FROM n",
        "DROP TABLE junk",
        "PRAGMA wal_checkpoint(TRUNCATE)",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&app.db.write)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn the_page_shows_the_disk_level_and_parts() {
    let app = app_with(&[]).await;
    probe(&app, 40_000_000_000, 7_200_000_000);
    featherpost::jobs::storage::tick(&app.state).await.unwrap();
    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage", VI).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("82%"), "{body}");
    assert!(body.contains("32,8 GB / 40,0 GB"), "{body}");
    assert!(body.contains("level-chip level-warning"), "{body}");
    assert!(body.contains("Mức cảnh báo"), "{body}");
    // The parts legend and bar.
    assert!(body.contains("Ảnh · "), "{body}");
    assert!(body.contains("Hệ thống &amp; khác · "), "{body}");
    assert!(body.contains("class=\"parts-bar\""), "{body}");
    // The built tools, the alerts and backup cards.
    assert!(body.contains("File lớn nhất"));
    assert!(body.contains("Thu gọn database"));
    assert!(body.contains("href=\"/admin/storage/vacuum\""));
    assert!(body.contains("Ảnh không bài nào dùng"));
    assert!(body.contains("Làm trống thùng rác"));
    assert!(body.contains("File mồ côi"));
    assert!(body.contains("href=\"/admin/storage/revisions\""));
    assert!(body.contains("href=\"/admin/storage/recompress\""));
    assert!(body.contains("Gửi cảnh báo tới"));
    assert!(body.contains("/admin/settings/alerts"));
    assert!(
        !body.contains("Sẽ có trong"),
        "coming-soon text still shown"
    );
    assert!(!body.contains("style="));
    assert!(!body.contains("data-run-active"));
}

#[tokio::test]
async fn before_the_first_measurement_the_page_says_measuring() {
    let app = app_with(&[]).await;
    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage", VI).await;
    assert_eq!(status, 200);
    assert!(body.contains("Đang đo…"), "{body}");
    assert!(!body.contains("style="));
}

#[tokio::test]
async fn largest_files_lists_the_biggest_first_with_their_posts() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let small = media_row(&app, 1, "small-one.png", 1_000_000).await;
    let big = media_row(&app, 2, "big-one.png", 3_000_000).await;
    let post = featherpost::services::posts::create(&app.db, &user)
        .await
        .unwrap();
    sqlx::query("UPDATE posts SET title = 'Chuyến đi Đà Lạt' WHERE id = ?")
        .bind(post)
        .execute(&app.db.write)
        .await
        .unwrap();
    sqlx::query("INSERT INTO post_media (post_id, media_id) VALUES (?, ?)")
        .bind(post)
        .bind(big)
        .execute(&app.db.write)
        .await
        .unwrap();
    let _ = small;

    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage/largest", VI).await;
    assert_eq!(status, 200, "{body}");
    let at = |s: &str| body.find(s).unwrap_or_else(|| panic!("{s}: {body}"));
    assert!(at("big-one.png") < at("small-one.png"));
    assert!(body.contains("3 MB"), "{body}");
    assert!(body.contains("Chuyến đi Đà Lạt"), "{body}");
    assert!(
        body.contains(&format!("/admin/posts/{post}/edit")),
        "{body}"
    );
    // View only: no form fields, no confirm.
    assert!(!body.contains("name=\"item\""));
    assert!(!body.contains("type=\"submit\""));
    assert!(!body.contains("style="));
    // Nothing to post.
    let cookie = signed_in(&app).await;
    let (status, _, _) = post_form_from(
        &app,
        HOST,
        "/admin/storage/largest",
        &cookie,
        &format!("_csrf={CSRF}&item=db"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn vacuum_is_refused_without_room_on_the_disk() {
    let app = app_with(&[]).await;
    // Less free disk than the database takes.
    probe(&app, 1_000_000_000_000, 1_000);
    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage/vacuum", VI).await;
    assert_eq!(status, 200);
    assert!(body.contains("Không đủ chỗ trống trên ổ"), "{body}");
    assert!(!body.contains("type=\"submit\""), "{body}");
    assert!(!body.contains("style="));

    let cookie = signed_in(&app).await;
    let (status, _, body) = post_form_from(
        &app,
        HOST,
        "/admin/storage/vacuum",
        &cookie,
        &format!("_csrf={CSRF}&item=db"),
        VI,
        None,
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("Không đủ chỗ trống trên ổ"), "{body}");
    assert_eq!(count(&app, "SELECT COUNT(*) FROM cleanup_runs").await, 0);
}

#[tokio::test]
async fn vacuum_estimate_counts_the_wal_it_truncates() {
    let app = app_with(&[]).await;
    // Writes left in the WAL, no free pages.
    for sql in [
        "CREATE TABLE kept (x BLOB)",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500) \
         INSERT INTO kept SELECT randomblob(2000) FROM n",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&app.db.write)
            .await
            .unwrap();
    }
    let mut wal = app.state.cfg.database_path.as_os_str().to_owned();
    wal.push("-wal");
    let wal = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    assert!(wal > 500_000, "wal {wal}");
    let estimate = cleanup::vacuum::estimate(&app.state).await.unwrap();
    assert!(estimate >= wal, "estimate {estimate} < wal {wal}");
}

#[tokio::test]
async fn vacuum_runs_frees_space_audits_and_notifies() {
    let app = app_with(&[]).await;
    make_free_pages(&app).await;
    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage/vacuum", VI).await;
    assert_eq!(status, 200);
    assert!(body.contains("type=\"submit\""), "{body}");
    assert!(body.contains("name=\"item\" value=\"db\""), "{body}");

    let cookie = signed_in(&app).await;
    let (status, headers, _) = post_form_from(
        &app,
        HOST,
        "/admin/storage/vacuum",
        &cookie,
        &format!("_csrf={CSRF}&item=db"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(headers["location"], "/admin/storage");

    // Running: the page shows the card and locks the tools.
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage", VI).await;
    assert!(body.contains("data-run-active"), "{body}");
    assert!(body.contains("<progress"), "{body}");
    assert!(body.contains("các công cụ khác tạm khóa"), "{body}");
    assert!(body.contains("Tải lại"), "{body}");
    assert!(body.contains("aria-disabled=\"true\""), "{body}");
    assert!(!body.contains("style="));

    let (status, _, json) = get_signed_in(&app, HOST, "/admin/storage/run", &[]).await;
    assert_eq!(status, 200);
    let run: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(run["status"], "running");
    assert_eq!(run["total"], 1);
    assert_eq!(run["done"], 0);

    let id = featherpost::jobs::cleanup::run_pending(&app.state)
        .await
        .unwrap()
        .expect("a run");
    let (status, freed): (String, i64) =
        sqlx::query_as("SELECT status, freed_bytes FROM cleanup_runs WHERE id = ?")
            .bind(id)
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(status, "done");
    assert!(freed > 0, "freed {freed}");

    let (_, _, json) = get_signed_in(&app, HOST, "/admin/storage/run", &[]).await;
    let run: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(run["status"], "done");
    assert_eq!(run["done"], 1);
    assert_eq!(run["total"], 1);
    assert!(run["freed_text"].is_string());

    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'storage.vacuum'"
        )
        .await,
        1
    );
    let params: String =
        sqlx::query_scalar("SELECT params FROM notifications WHERE kind = 'cleanup.finished'")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    let params: serde_json::Value = serde_json::from_str(&params).unwrap();
    assert_eq!(params["tool"], "vacuum");
    assert_eq!(params["status"], "done");
    assert_eq!(params["done"], 1);
    assert!(params["freed"].as_u64().unwrap() > 0);
    // The snapshot was refreshed.
    assert!(app.state.storage_snapshot.read().unwrap().is_some());

    // Finished: the page shows the result, the tools are open again.
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage", VI).await;
    assert!(!body.contains("data-run-active"));
    assert!(body.contains("Đã xong: Thu gọn database"), "{body}");
    assert!(!body.contains("aria-disabled=\"true\""));
    // Nothing more to run.
    assert!(
        featherpost::jobs::cleanup::run_pending(&app.state)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn one_run_at_a_time() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    cleanup::start(&app.state, &user, Tool::Vacuum, vec!["db".into()])
        .await
        .unwrap();
    let second = cleanup::start(&app.state, &user, Tool::Vacuum, vec!["db".into()]).await;
    assert!(
        matches!(second, Err(ServiceError::Conflict("cleanup_running"))),
        "{second:?}"
    );

    let cookie = signed_in(&app).await;
    let (status, _, body) = post_form_from(
        &app,
        HOST,
        "/admin/storage/vacuum",
        &cookie,
        &format!("_csrf={CSRF}&item=db"),
        VI,
        None,
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("Đang chạy một công cụ khác"), "{body}");
    assert_eq!(count(&app, "SELECT COUNT(*) FROM cleanup_runs").await, 1);
}

#[tokio::test]
async fn a_run_left_running_is_interrupted_by_a_restart() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let id = cleanup::start(&app.state, &user, Tool::Vacuum, vec!["db".into()])
        .await
        .unwrap();
    let app = restart(app).await;
    let status: String = sqlx::query_scalar("SELECT status FROM cleanup_runs WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(status, "interrupted");
    assert!(
        featherpost::jobs::cleanup::run_pending(&app.state)
            .await
            .unwrap()
            .is_none()
    );
    // Offered again.
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage/vacuum", VI).await;
    assert!(body.contains("type=\"submit\""), "{body}");
}

#[tokio::test]
async fn a_confirm_with_too_many_items_is_refused() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let mut body = format!("_csrf={CSRF}");
    for i in 0..5_001 {
        body.push_str(&format!("&item=k{i}"));
    }
    let (status, _, page) = post_form_from(
        &app,
        HOST,
        "/admin/storage/vacuum",
        &cookie,
        &body,
        VI,
        None,
    )
    .await;
    assert_eq!(status, 422, "{page}");
    assert!(page.contains("Chọn từ 1 đến 5.000 mục."), "{page}");
    let (status, _, _) = post_form_from(
        &app,
        HOST,
        "/admin/storage/vacuum",
        &cookie,
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 422);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM cleanup_runs").await, 0);
}

#[tokio::test]
async fn unknown_tools_are_not_found() {
    let app = app_with(&[]).await;
    let (status, _, _) = get_signed_in(&app, HOST, "/admin/storage/nope", &[]).await;
    assert_eq!(status, 404);
    let (status, _, json) = get_signed_in(&app, HOST, "/admin/storage/run", &[]).await;
    assert_eq!(status, 200);
    assert_eq!(json, "null");
}

#[tokio::test]
async fn a_confirm_needs_the_csrf_token() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, _) = post_form_from(
        &app,
        HOST,
        "/admin/storage/vacuum",
        &cookie,
        "item=db",
        &[],
        None,
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM cleanup_runs").await, 0);
}

#[tokio::test]
async fn a_vacuum_that_finds_no_room_at_run_time_fails_and_unlocks() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    // The preview and the confirm pass...
    let id = cleanup::start(&app.state, &user, Tool::Vacuum, vec!["db".into()])
        .await
        .unwrap();
    // ...then the disk fills before the run.
    probe(&app, 1_000_000_000_000, 1_000);
    featherpost::jobs::cleanup::run_pending(&app.state)
        .await
        .unwrap();
    let (status, done, error): (String, i64, Option<String>) =
        sqlx::query_as("SELECT status, done, error FROM cleanup_runs WHERE id = ?")
            .bind(id)
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(done, 0);
    // A stable code, not a catalog key or English text.
    assert_eq!(error.as_deref(), Some("vacuum_no_room"));

    let (severity, params): (String, String) = sqlx::query_as(
        "SELECT severity, params FROM notifications WHERE kind = 'cleanup.finished'",
    )
    .fetch_one(&app.db.read)
    .await
    .unwrap();
    assert_eq!(severity, "warning");
    let params: serde_json::Value = serde_json::from_str(&params).unwrap();
    assert_eq!(params["status"], "failed");
    assert_eq!(params["error"], "vacuum_no_room");
    let reason = "không đủ chỗ trống trên ổ để thu gọn";
    let text = featherpost::services::notifications::text(
        featherpost::render::i18n::Locale::Vi,
        "cleanup.finished",
        &params,
    );
    assert!(text.contains(reason), "{text}");
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/notifications", VI).await;
    assert!(body.contains(reason), "{body}");

    let details: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'storage.vacuum'")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(details.len(), 1);
    let detail: serde_json::Value = serde_json::from_str(&details[0]).unwrap();
    assert_eq!(detail["status"], "failed");
    assert_eq!(detail["items"], serde_json::json!(["db"]));

    // The page says so, and the lock is released.
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage", VI).await;
    assert!(body.contains("Dừng vì lỗi: Thu gọn database"), "{body}");
    assert!(body.contains(reason), "the reason is shown: {body}");
    probe(&app, 1_000_000_000_000, 900_000_000_000);
    cleanup::start(&app.state, &user, Tool::Vacuum, vec!["db".into()])
        .await
        .unwrap();
}

#[tokio::test]
async fn an_item_that_no_longer_qualifies_is_skipped_and_counted() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let id = cleanup::start(&app.state, &user, Tool::Vacuum, vec!["other".into()])
        .await
        .unwrap();
    featherpost::jobs::cleanup::run_pending(&app.state)
        .await
        .unwrap();
    let row: (String, i64, i64, i64) =
        sqlx::query_as("SELECT status, done, skipped, freed_bytes FROM cleanup_runs WHERE id = ?")
            .bind(id)
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(row, ("done".to_string(), 0, 1, 0));
    let params: String =
        sqlx::query_scalar("SELECT params FROM notifications WHERE kind = 'cleanup.finished'")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    let params: serde_json::Value = serde_json::from_str(&params).unwrap();
    assert_eq!(params["skipped"], 1);
    assert_eq!(params["status"], "done");
}
