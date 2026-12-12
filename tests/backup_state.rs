//! What a start does with the backup state a stop left behind.

mod common;

use common::*;
use featherpost::repo;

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
