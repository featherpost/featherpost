//! The backup tables: runs, the remote objects this blog wrote, the packs
//! each backup needs, the files already sent, and the content change
//! counter (`content_version`, bumped by triggers) that lets a scheduled
//! run skip when nothing changed.
//!
//! This file holds the runs and the counter; the objects and the files
//! sent are in `backup_objects.rs`, the database copy a backup carries in
//! `backup_snapshot.rs`. Both are re-exported here, so every query is
//! `repo::backups::…`.

use anyhow::Context;
use sqlx::SqliteExecutor;

pub use super::backup_objects::{
    NewObject, ObjectRow, SentFile, clear_sent_files, clear_sent_files_for_pack, count_objects,
    delete_object, delete_sent_files, forget_destination, forget_other_places, insert_object,
    link_manifest_packs, manifest_pack_ids, manifests, objects_by_ids, objects_of_kind,
    remote_bytes, sent_files, stamp_taken, unreferenced_packs, upsert_sent_files,
};
pub use super::backup_snapshot::{SnapshotInfo, inspect_snapshot, strip_snapshot, vacuum_into};

/// One backup attempt.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct RunRow {
    pub id: i64,
    pub kind: String,
    pub status: String,
    pub destination: String,
    pub stamp: Option<String>,
    pub db_bytes: i64,
    pub files_new: i64,
    /// Files that changed or vanished while read (sent by the next run).
    pub files_dropped: i64,
    pub bytes_sent: i64,
    pub removed: i64,
    pub freed_bytes: i64,
    pub error: Option<String>,
    pub started_by: Option<i64>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

/// What a run did, stored when it ends.
#[derive(Clone, Copy, Debug, Default)]
pub struct RunCounts {
    pub db_bytes: i64,
    pub files_new: i64,
    pub files_dropped: i64,
    pub bytes_sent: i64,
    pub removed: i64,
    pub freed_bytes: i64,
}

const RUN_COLUMNS: &str = "id, kind, status, destination, stamp, db_bytes, files_new, \
     files_dropped, bytes_sent, removed, freed_bytes, error, started_by, started_at, finished_at";

/// The change counter now.
pub async fn content_seq(db: impl SqliteExecutor<'_>) -> anyhow::Result<i64> {
    sqlx::query_scalar("SELECT seq FROM content_version WHERE id = 1")
        .fetch_one(db)
        .await
        .context("cannot read the content counter")
}

/// Count a change the triggers cannot see (files removed without a row
/// change).
pub async fn bump_content(db: impl SqliteExecutor<'_>) -> anyhow::Result<()> {
    sqlx::query("UPDATE content_version SET seq = seq + 1 WHERE id = 1")
        .execute(db)
        .await
        .context("cannot bump the content counter")?;
    Ok(())
}

/// Insert a `running` run; `None` when another run is already running (the
/// unique index `backup_runs_one_running`).
pub async fn insert_run(
    db: impl SqliteExecutor<'_>,
    kind: &str,
    destination: &str,
    started_by: Option<i64>,
) -> anyhow::Result<Option<i64>> {
    sqlx::query_scalar(
        "INSERT INTO backup_runs (kind, status, destination, started_by) \
         VALUES (?, 'running', ?, ?) ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(kind)
    .bind(destination)
    .bind(started_by)
    .fetch_optional(db)
    .await
    .context("cannot start a backup run")
}

/// The run in progress, if any.
pub async fn running_run(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs WHERE status = 'running'"
    )))
    .fetch_optional(db)
    .await
    .context("cannot read the running backup run")
}

/// End a run with its status, counts and the stamp or error.
pub async fn finish_run(
    db: impl SqliteExecutor<'_>,
    id: i64,
    status: &str,
    counts: &RunCounts,
    stamp: Option<&str>,
    error: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE backup_runs SET status = ?, db_bytes = ?, files_new = ?, files_dropped = ?, \
         bytes_sent = ?, removed = ?, freed_bytes = ?, stamp = ?, error = ?, \
         finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(status)
    .bind(counts.db_bytes)
    .bind(counts.files_new)
    .bind(counts.files_dropped)
    .bind(counts.bytes_sent)
    .bind(counts.removed)
    .bind(counts.freed_bytes)
    .bind(stamp)
    .bind(error)
    .bind(id)
    .execute(db)
    .await
    .context("cannot end a backup run")?;
    Ok(())
}

/// Mark the runs a stop left `running` as interrupted; returns how many.
pub async fn interrupt_running(db: impl SqliteExecutor<'_>) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "UPDATE backup_runs SET status = 'interrupted', \
         finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE status = 'running'",
    )
    .execute(db)
    .await
    .context("cannot mark the backup runs interrupted")?;
    Ok(done.rows_affected())
}

/// One page of runs, newest first (`page` from 1), and the total count.
pub async fn runs_page(
    db: &crate::db::Db,
    page: u32,
    per_page: u32,
) -> anyhow::Result<(Vec<RunRow>, i64)> {
    let offset = i64::from(page.saturating_sub(1)) * i64::from(per_page);
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs ORDER BY started_at DESC, id DESC \
         LIMIT ? OFFSET ?"
    )))
    .bind(i64::from(per_page))
    .bind(offset)
    .fetch_all(&db.read)
    .await
    .context("cannot list the backup runs")?;
    let total = sqlx::query_scalar("SELECT COUNT(*) FROM backup_runs")
        .fetch_one(&db.read)
        .await
        .context("cannot count the backup runs")?;
    Ok((rows, total))
}

/// The newest run of a kind (`scheduled`, `manual`, `restore_check`).
pub async fn last_run(db: impl SqliteExecutor<'_>, kind: &str) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs WHERE kind = ? \
         ORDER BY started_at DESC, id DESC LIMIT 1"
    )))
    .bind(kind)
    .fetch_optional(db)
    .await
    .context("cannot read the last backup run")
}

/// One run.
pub async fn run_by_id(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(db)
    .await
    .context("cannot read a backup run")
}

/// The newest run of a kind started before run `before` (by id).
pub async fn previous_run(
    db: impl SqliteExecutor<'_>,
    kind: &str,
    before: i64,
) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs WHERE kind = ? AND id < ? \
         ORDER BY id DESC LIMIT 1"
    )))
    .bind(kind)
    .bind(before)
    .fetch_optional(db)
    .await
    .context("cannot read the previous backup run")
}

/// The newest finished backup run (scheduled or manual, not a restore
/// check), whatever its result.
pub async fn last_finished_backup(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs \
         WHERE kind IN ('scheduled', 'manual') AND status != 'running' \
         ORDER BY started_at DESC, id DESC LIMIT 1"
    )))
    .fetch_optional(db)
    .await
    .context("cannot read the last backup run")
}

/// The newest successful backup run (scheduled or manual).
pub async fn last_success(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs \
         WHERE kind IN ('scheduled', 'manual') AND status = 'success' \
         ORDER BY started_at DESC, id DESC LIMIT 1"
    )))
    .fetch_optional(db)
    .await
    .context("cannot read the last successful backup")
}

/// Delete the finished runs started before `cutoff` (an ISO timestamp);
/// returns how many.
pub async fn purge_runs_before(db: impl SqliteExecutor<'_>, cutoff: &str) -> anyhow::Result<u64> {
    let done = sqlx::query("DELETE FROM backup_runs WHERE started_at < ? AND status != 'running'")
        .bind(cutoff)
        .execute(db)
        .await
        .context("cannot purge old backup runs")?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::{notifications, settings, users};

    async fn seq(db: &crate::db::Db) -> i64 {
        content_seq(&db.read).await.unwrap()
    }
    /// `users_content_update` names its columns by hand: every `users`
    /// column but `last_login_at` must be in it, or a change to a new
    /// column would not count as content for the backup job.
    #[tokio::test]
    async fn users_trigger_watches_every_column_but_last_login() {
        let (_dir, db) = test_db().await;
        let sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'users_content_update'",
        )
        .fetch_one(&db.read)
        .await
        .unwrap();
        let start = sql.find("UPDATE OF").expect("UPDATE OF") + "UPDATE OF".len();
        let end = sql.find(" ON users").expect("ON users");
        let mut watched: Vec<String> = sql[start..end]
            .split(',')
            .map(|c| c.trim().to_string())
            .collect();
        watched.sort();
        let mut columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('users')")
                .fetch_all(&db.read)
                .await
                .unwrap();
        columns.retain(|c| c != "last_login_at");
        columns.sort();
        assert_eq!(watched, columns);
    }

    #[tokio::test]
    async fn counter_bumps_on_content_tables() {
        let (_dir, db) = test_db().await;
        let before = seq(&db).await;
        let user = users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let after_user = seq(&db).await;
        assert!(after_user > before);
        crate::repo::posts::insert(&db.write, user).await.unwrap();
        assert!(seq(&db).await > after_user);
    }

    const CONTENT_TABLES: [&str; 13] = [
        "users",
        "user_identities",
        "posts",
        "post_revisions",
        "tags",
        "post_tags",
        "site_images",
        "themes",
        "html_page_versions",
        "media",
        "post_media",
        "about_page",
        "portfolio_page",
    ];

    #[tokio::test]
    async fn every_content_table_has_insert_update_and_delete_triggers() {
        let (_dir, db) = test_db().await;
        let names: Vec<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'trigger'")
                .fetch_all(&db.read)
                .await
                .unwrap();
        for table in CONTENT_TABLES {
            for event in ["insert", "update", "delete"] {
                let name = format!("{table}_content_{event}");
                assert!(names.contains(&name), "missing trigger {name}");
            }
        }
        for event in ["insert", "update", "delete"] {
            let name = format!("settings_content_{event}");
            assert!(names.contains(&name), "missing trigger {name}");
        }
        assert_eq!(names.len(), CONTENT_TABLES.len() * 3 + 3 + 6);
    }

    #[tokio::test]
    async fn content_updates_and_deletes_bump() {
        let (_dir, db) = test_db().await;
        let user = users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let post = crate::repo::posts::insert(&db.write, user).await.unwrap();
        let before = seq(&db).await;
        sqlx::query("UPDATE posts SET updated_at = updated_at WHERE id = ?")
            .bind(post)
            .execute(&db.write)
            .await
            .unwrap();
        let updated = seq(&db).await;
        assert!(updated > before);
        sqlx::query("DELETE FROM posts WHERE id = ?")
            .bind(post)
            .execute(&db.write)
            .await
            .unwrap();
        assert!(seq(&db).await > updated);
    }

    #[tokio::test]
    async fn content_setting_update_and_delete_bump() {
        let (_dir, db) = test_db().await;
        let before = seq(&db).await;
        settings::set(&db.write, "site_title", "Một").await.unwrap();
        let inserted_or_updated = seq(&db).await;
        assert!(inserted_or_updated > before);
        settings::set(&db.write, "site_title", "Hai").await.unwrap();
        let updated = seq(&db).await;
        assert!(updated > inserted_or_updated);
        settings::delete(&db.write, "site_title").await.unwrap();
        assert!(seq(&db).await > updated);
    }

    #[tokio::test]
    async fn counter_ignores_noisy_settings() {
        let (_dir, db) = test_db().await;
        let before = seq(&db).await;
        for key in [
            "storage_snapshot",
            "alert_disk_level",
            "update_latest",
            "backup_keep",
        ] {
            settings::set(&db.write, key, "x").await.unwrap();
            settings::set(&db.write, key, "y").await.unwrap();
            settings::delete(&db.write, key).await.unwrap();
        }
        assert_eq!(seq(&db).await, before);
        settings::set(&db.write, "site_title", "Mới").await.unwrap();
        assert!(seq(&db).await > before);
    }

    #[tokio::test]
    async fn counter_ignores_sessions_and_notifications() {
        let (_dir, db) = test_db().await;
        let user = users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let before = seq(&db).await;
        sqlx::query(
            "INSERT INTO sessions (id, user_id, expires_at) VALUES ('s', ?, '2999-01-01T00:00:00Z')",
        )
        .bind(user)
        .execute(&db.write)
        .await
        .unwrap();
        notifications::insert(&db.write, "x.y", "info", &serde_json::json!({}), None)
            .await
            .unwrap();
        assert_eq!(seq(&db).await, before);
    }

    #[tokio::test]
    async fn bump_content_adds_one() {
        let (_dir, db) = test_db().await;
        let before = seq(&db).await;
        bump_content(&db.write).await.unwrap();
        assert_eq!(seq(&db).await, before + 1);
    }

    #[tokio::test]
    async fn one_running_run() {
        let (_dir, db) = test_db().await;
        let first = insert_run(&db.write, "manual", "s3", None).await.unwrap();
        assert!(first.is_some());
        assert!(
            insert_run(&db.write, "scheduled", "s3", None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            running_run(&db.read).await.unwrap().unwrap().id,
            first.unwrap()
        );
        finish_run(
            &db.write,
            first.unwrap(),
            "success",
            &RunCounts::default(),
            Some("t"),
            None,
        )
        .await
        .unwrap();
        assert!(
            insert_run(&db.write, "scheduled", "s3", None)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn interrupt_running_marks_interrupted() {
        let (_dir, db) = test_db().await;
        let id = insert_run(&db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupt_running(&db.write).await.unwrap(), 1);
        assert_eq!(interrupt_running(&db.write).await.unwrap(), 0);
        let (runs, total) = runs_page(&db, 1, 10).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(runs[0].id, id);
        assert_eq!(runs[0].status, "interrupted");
        assert!(runs[0].finished_at.is_some());
    }

    #[tokio::test]
    async fn purge_removes_old_finished_runs_only() {
        let (_dir, db) = test_db().await;
        let id = insert_run(&db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        finish_run(
            &db.write,
            id,
            "failed",
            &RunCounts::default(),
            None,
            Some("e"),
        )
        .await
        .unwrap();
        let running = insert_run(&db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE backup_runs SET started_at = '2000-01-01T00:00:00.000Z'")
            .execute(&db.write)
            .await
            .unwrap();
        assert_eq!(
            purge_runs_before(&db.write, "2001-01-01T00:00:00.000Z")
                .await
                .unwrap(),
            1
        );
        assert_eq!(running_run(&db.read).await.unwrap().unwrap().id, running);
        assert!(last_run(&db.read, "scheduled").await.unwrap().is_none());
    }

    async fn run(db: &crate::db::Db, kind: &str, status: &str) -> i64 {
        let id = insert_run(&db.write, kind, "s3", None)
            .await
            .unwrap()
            .unwrap();
        finish_run(&db.write, id, status, &RunCounts::default(), None, None)
            .await
            .unwrap();
        id
    }

    #[tokio::test]
    async fn last_finished_and_last_success_skip_checks_and_running() {
        let (_dir, db) = test_db().await;
        assert!(last_finished_backup(&db.read).await.unwrap().is_none());
        assert!(last_success(&db.read).await.unwrap().is_none());
        let ok = run(&db, "scheduled", "success").await;
        let failed = run(&db, "manual", "failed").await;
        run(&db, "restore_check", "success").await;
        insert_run(&db.write, "scheduled", "s3", None)
            .await
            .unwrap();
        assert_eq!(
            last_finished_backup(&db.read).await.unwrap().unwrap().id,
            failed
        );
        assert_eq!(last_success(&db.read).await.unwrap().unwrap().id, ok);
    }
}
