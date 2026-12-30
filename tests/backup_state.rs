//! What a start does with the backup state a stop left behind, and which
//! changes make a scheduled run back up.

mod common;

use common::*;
use featherpost::repo;
use featherpost::services::backup::run::{RunKind, RunOutcome, run};
use featherpost::services::portfolio;
use featherpost::services::remote::test_support::FsRemote;

/// A PDF for the About page changes a file and a row; saying it is still
/// right changes the row alone. Both must reach the next scheduled backup.
#[tokio::test]
async fn a_pdf_change_is_a_change_for_the_backup() {
    let app = app_with(&[
        ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
        ("BACKUP_S3_BUCKET", "b"),
        ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
        ("BACKUP_S3_SECRET_KEY", "secret-key"),
    ])
    .await;
    about_post(&app, "text", true).await;
    let admin = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let remote = FsRemote::new(dir.path().join("remote"));
    let start: jiff::Timestamp = "2026-12-12T09:00:00Z".parse().unwrap();
    let scheduled = async |hours: i64| {
        let at = start + jiff::SignedDuration::from_hours(hours);
        let parts = app.state.backup_parts();
        match run(&parts, &remote, RunKind::Scheduled, None, at)
            .await
            .unwrap()
        {
            RunOutcome::Success { .. } => true,
            RunOutcome::Skipped { .. } => false,
            other => panic!("expected a backup or a skip, got {other:?}"),
        }
    };
    assert!(scheduled(0).await);
    assert!(!scheduled(6).await, "nothing changed");

    let file = dir.path().join("upload");
    std::fs::write(&file, b"%PDF-1.4\ncv").unwrap();
    portfolio::set_pdf(&app.state.portfolio_parts(), &admin, "cv.pdf", &file)
        .await
        .unwrap();
    assert!(scheduled(12).await, "a PDF was added");
    assert!(!scheduled(18).await, "nothing changed");

    let parts = app.state.portfolio_parts();
    let shown = portfolio::overview(&parts, &admin)
        .await
        .unwrap()
        .pdf_shown();
    portfolio::confirm_pdf(&parts, &admin, &shown)
        .await
        .unwrap();
    assert!(scheduled(24).await, "the PDF was confirmed");
}

#[tokio::test]
async fn a_restart_interrupts_a_running_backup_and_clears_its_working_folder() {
    let app = app_with(&[]).await;
    let id = repo::backups::insert_run(&app.db.write, "manual", "s3", None)
        .await
        .unwrap()
        .unwrap();
    let tmp = data_dir(&app).join("tmp").join("backup");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("leftover.age"), b"x").unwrap();

    let app = restart(app).await;

    let status: String = sqlx::query_scalar("SELECT status FROM backup_runs WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(status, "interrupted");
    assert!(!tmp.exists());
    // A new run can start.
    assert!(
        repo::backups::insert_run(&app.db.write, "manual", "s3", None)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn migration_0013_keeps_runs_and_accepts_export() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    let dir = tempfile::tempdir().unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(dir.path().join("fp.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
    featherpost::db::MIGRATOR.run_to(12, &pool).await.unwrap();
    sqlx::query(
        "INSERT INTO backup_runs (id, kind, status, destination, stamp, db_bytes, files_new, \
         files_dropped, bytes_sent, removed, freed_bytes, error, started_at, finished_at) \
         VALUES (7, 'manual', 'success', 's3', '20261212T090000Z', 11, 2, 3, 44, 5, 66, NULL, \
         '2026-12-12T09:00:00.000Z', '2026-12-12T09:01:00.000Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    featherpost::db::MIGRATOR.run(&pool).await.unwrap();

    let row: (
        i64,
        String,
        String,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        String,
    ) = sqlx::query_as(
        "SELECT id, kind, status, destination, stamp, db_bytes, files_new, files_dropped, \
             bytes_sent, removed, freed_bytes, finished_at FROM backup_runs",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            7,
            "manual".into(),
            "success".into(),
            "s3".into(),
            "20261212T090000Z".into(),
            11,
            2,
            3,
            44,
            5,
            66,
            "2026-12-12T09:01:00.000Z".into()
        )
    );

    sqlx::query(
        "INSERT INTO backup_runs (kind, status, destination) VALUES ('export', 'running', 'download')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for kind in ["manual", "export", "scheduled", "restore_check"] {
        let second = sqlx::query(
            "INSERT INTO backup_runs (kind, status, destination) VALUES (?, 'running', 's3')",
        )
        .bind(kind)
        .execute(&pool)
        .await;
        assert!(second.is_err(), "a second running {kind} row must fail");
    }
}
