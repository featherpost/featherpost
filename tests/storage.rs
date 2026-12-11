//! The storage monitor: the 0011 migration, the disk reading, the parts of
//! the snapshot and the cached snapshot across a restart.

mod common;

use std::path::Path;

use featherpost::db;
use featherpost::jobs;
use featherpost::services::storage::{self, DiskUsage, Level};

const GB: u64 = 1_000_000_000;

/// Fix the disk reading of `app` to `total` bytes with `free` available.
fn probe(app: &common::TestApp, total: u64, free: u64) {
    *app.state.disk_probe.write().unwrap() = Some(DiskUsage {
        total,
        free,
        used: total - free,
    });
}

fn write_file(path: &Path, len: usize) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, vec![b'x'; len]).unwrap();
}

/// A media path of the stored form `aa/<sha256>.png`, from one hex digit.
fn media_path(digit: char) -> (String, String) {
    let sha: String = std::iter::repeat_n(digit, 64).collect();
    (format!("{}/{sha}.png", &sha[..2]), sha)
}

async fn assert_m13_schema(pool: &sqlx::SqlitePool, label: &str) {
    for table in ["notifications", "notification_deliveries", "cleanup_runs"] {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(n, 1, "{label}: table {table}");
    }
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('media') WHERE name = 'recompressed_at'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(n, 1, "{label}: media.recompressed_at");
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'cleanup_runs_one_running'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(n, 1, "{label}: cleanup_runs_one_running");
}

#[tokio::test]
async fn migration_applies_on_a_fresh_database() {
    let app = common::app_with(&[]).await;
    assert_m13_schema(&app.db.read, "fresh").await;
}

#[tokio::test]
async fn migration_applies_after_an_upgrade() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/upgrade");
    let mut fixtures: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "db"))
        .collect();
    fixtures.sort();
    assert!(!fixtures.is_empty());
    for fixture in fixtures {
        let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
        let tmp = tempfile::tempdir().unwrap();
        let copy = tmp.path().join("blog.db");
        std::fs::copy(&fixture, &copy).unwrap();
        let database = db::open(&copy, &tmp.path().join("backups")).await.unwrap();
        assert_m13_schema(&database.read, &name).await;
        // The new tables take rows.
        sqlx::query("INSERT INTO notifications (kind, severity) VALUES ('disk.level', 'warning')")
            .execute(&database.write)
            .await
            .unwrap();
        database.close().await;
    }
}

#[tokio::test]
async fn tick_reads_the_probe_and_sets_the_level() {
    let app = common::app_with(&[]).await;
    probe(&app, 40 * GB, 7_200_000_000);
    let snap = jobs::storage::tick(&app.state).await.unwrap();
    assert_eq!(snap.level, Level::Warning);
    assert_eq!(snap.disk.percent(), 82);
    assert_eq!(snap.disk.used, 32_800_000_000);
    assert!(snap.parts.is_some());
    assert!(!snap.measured_at.is_empty());
}

#[tokio::test]
async fn a_media_file_counts_in_images() {
    let app = common::app_with(&[]).await;
    probe(&app, 1000 * GB, 900 * GB);
    let (path, _) = media_path('a');
    write_file(&app.state.cfg.media_dir().join(&path), 12_345);
    let snap = jobs::storage::tick(&app.state).await.unwrap();
    let parts = snap.parts.unwrap();
    assert_eq!(parts.images, 12_345);
    assert_eq!(parts.trash, 0);
    assert_eq!(parts.revisions, 0);
    assert!(parts.database > 0, "the database file has a size");
}

#[tokio::test]
async fn trashed_posts_count_in_trash_not_html_or_images() {
    let app = common::app_with(&[]).await;
    probe(&app, 1000 * GB, 900 * GB);
    let pages = app.state.cfg.pages_dir();
    let media = app.state.cfg.media_dir();

    let live: i64 = sqlx::query_scalar("INSERT INTO posts (kind) VALUES ('html') RETURNING id")
        .fetch_one(&app.db.write)
        .await
        .unwrap();
    let trashed: i64 = sqlx::query_scalar(
        "INSERT INTO posts (kind, deleted_at) VALUES ('html', '2026-12-01T00:00:00.000Z') RETURNING id",
    )
    .fetch_one(&app.db.write)
    .await
    .unwrap();
    write_file(&pages.join(live.to_string()).join("v1/index.html"), 100);
    write_file(
        &pages.join(trashed.to_string()).join("v1/index.html"),
        1_000,
    );
    write_file(&pages.join(trashed.to_string()).join("v2/a.css"), 234);

    // An image only the trashed post uses (original and a variant) and one
    // the live post uses too.
    let (only_trashed, sha) = media_path('b');
    let (shared, sha2) = media_path('c');
    for (path, sha) in [(&only_trashed, &sha), (&shared, &sha2)] {
        sqlx::query(
            "INSERT INTO media (sha256, path, mime, size_bytes, width, height, original_name) \
             VALUES (?, ?, 'image/png', 1, 1, 1, 'a.png')",
        )
        .bind(sha)
        .bind(path)
        .execute(&app.db.write)
        .await
        .unwrap();
    }
    write_file(&media.join(&only_trashed), 500);
    write_file(&media.join(format!("bb/{sha}-640.webp")), 50);
    write_file(&media.join(&shared), 70);
    sqlx::query(
        "INSERT INTO post_media (post_id, media_id) \
         SELECT ?, id FROM media WHERE path = ? UNION ALL \
         SELECT ?, id FROM media WHERE path = ? UNION ALL \
         SELECT ?, id FROM media WHERE path = ?",
    )
    .bind(trashed)
    .bind(&only_trashed)
    .bind(trashed)
    .bind(&shared)
    .bind(live)
    .bind(&shared)
    .execute(&app.db.write)
    .await
    .unwrap();

    let parts = jobs::storage::tick(&app.state)
        .await
        .unwrap()
        .parts
        .unwrap();
    assert_eq!(parts.html, 100);
    assert_eq!(parts.images, 70);
    assert_eq!(parts.trash, 1_000 + 234 + 500 + 50);
}

#[tokio::test]
async fn other_is_never_negative() {
    let app = common::app_with(&[]).await;
    // The disk says 10 bytes are used; the files alone are more.
    probe(&app, 1000 * GB, 1000 * GB - 10);
    let (path, _) = media_path('d');
    write_file(&app.state.cfg.media_dir().join(&path), 10_000);
    let parts = jobs::storage::tick(&app.state)
        .await
        .unwrap()
        .parts
        .unwrap();
    assert_eq!(parts.other, 0);
    assert_eq!(parts.images, 10_000);
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_in_media_is_not_followed() {
    let app = common::app_with(&[]).await;
    probe(&app, 1000 * GB, 900 * GB);
    let outside = tempfile::tempdir().unwrap();
    write_file(&outside.path().join("big.bin"), 1_000_000);
    write_file(&outside.path().join("dir/inner.bin"), 1_000_000);
    let media = app.state.cfg.media_dir();
    std::fs::create_dir_all(&media).unwrap();
    std::os::unix::fs::symlink(outside.path().join("big.bin"), media.join("link.png")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("dir"), media.join("linked-dir")).unwrap();
    let parts = jobs::storage::tick(&app.state)
        .await
        .unwrap()
        .parts
        .unwrap();
    assert_eq!(parts.images, 0);
}

#[tokio::test]
async fn the_snapshot_survives_a_restart() {
    let app = common::app_with(&[]).await;
    probe(&app, 40 * GB, 7_200_000_000);
    let snap = jobs::storage::tick(&app.state).await.unwrap();

    let app = common::restart(app).await;
    // Before any tick: loaded into the cache at start.
    assert!(app.state.storage_snapshot.read().unwrap().is_some());
    let cached = storage::cached(&app.state.storage_parts()).await.unwrap();
    assert_eq!(cached.measured_at, snap.measured_at);
    assert_eq!(cached.disk, snap.disk);
    assert_eq!(cached.level, Level::Warning);
}

#[tokio::test]
async fn nothing_is_cached_before_the_first_tick() {
    let app = common::app_with(&[]).await;
    assert!(storage::cached(&app.state.storage_parts()).await.is_none());
}
