//! The `cleanup_runs` table: one storage cleanup run per row. The queries
//! the cleanup tools read are in `cleanup_tools.rs`, re-exported here, so
//! every query is `repo::cleanup::…`.

use anyhow::Context;
use sqlx::SqliteExecutor;

pub use super::cleanup_tools::{
    MediaBytes, TrashedPost, UnusedMedia, VersionBytes, cv_named, free_pages, html_post_exists,
    html_post_ids, largest_media, largest_versions, media_names, sha256_exists, theme_exists,
    theme_keys, trash_bytes, trashed_post, trashed_posts, unused_media, unused_media_bytes, vacuum,
    version_exists, version_keys,
};

/// One cleanup run.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Run {
    pub id: i64,
    pub tool: String,
    pub status: String,
    /// JSON array of the keys confirmed.
    pub items: String,
    pub total: i64,
    pub done: i64,
    pub skipped: i64,
    pub freed_bytes: i64,
    pub error: Option<String>,
    pub started_by: Option<i64>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

const COLUMNS: &str = "id, tool, status, items, total, done, skipped, freed_bytes, error, \
     started_by, started_at, finished_at";

/// Insert a `running` run; `None` when another run is already running
/// (the unique index `cleanup_runs_one_running`).
pub async fn insert_running(
    db: impl SqliteExecutor<'_>,
    tool: &str,
    items: &serde_json::Value,
    total: i64,
    started_by: Option<i64>,
) -> anyhow::Result<Option<i64>> {
    let inserted = sqlx::query_scalar(
        "INSERT INTO cleanup_runs (tool, status, items, total, started_by) \
         VALUES (?, 'running', ?, ?, ?) RETURNING id",
    )
    .bind(tool)
    .bind(items.to_string())
    .bind(total)
    .bind(started_by)
    .fetch_one(db)
    .await;
    match inserted {
        Ok(id) => Ok(Some(id)),
        Err(err)
            if err
                .as_database_error()
                .is_some_and(|e| e.is_unique_violation()) =>
        {
            Ok(None)
        }
        Err(err) => Err(err).context("cannot start a cleanup run"),
    }
}

/// The running run, if any.
pub async fn running(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<Run>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM cleanup_runs WHERE status = 'running'"
    )))
    .fetch_optional(db)
    .await
    .context("cannot read the running cleanup run")
}

/// The run that finished last, if it finished at or after `since`
/// (RFC 3339 UTC, the stored form).
pub async fn finished_since(
    db: impl SqliteExecutor<'_>,
    since: &str,
) -> anyhow::Result<Option<Run>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM cleanup_runs \
         WHERE status <> 'running' AND finished_at >= ? \
         ORDER BY finished_at DESC, id DESC LIMIT 1"
    )))
    .bind(since)
    .fetch_optional(db)
    .await
    .context("cannot read the last cleanup run")
}

/// Store the progress of run `id`.
pub async fn set_progress(
    db: impl SqliteExecutor<'_>,
    id: i64,
    done: i64,
    skipped: i64,
    freed_bytes: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE cleanup_runs SET done = ?, skipped = ?, freed_bytes = ? \
         WHERE id = ? AND status = 'running'",
    )
    .bind(done)
    .bind(skipped)
    .bind(freed_bytes)
    .bind(id)
    .execute(db)
    .await
    .with_context(|| format!("cannot store the progress of cleanup run {id}"))?;
    Ok(())
}

/// End run `id` with `status` (`done` or `failed`) and `error`; `false`
/// when it was no longer running.
pub async fn finish(
    db: impl SqliteExecutor<'_>,
    id: i64,
    status: &str,
    error: Option<&str>,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE cleanup_runs SET status = ?, error = ?, \
         finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         WHERE id = ? AND status = 'running'",
    )
    .bind(status)
    .bind(error)
    .bind(id)
    .execute(db)
    .await
    .with_context(|| format!("cannot finish cleanup run {id}"))?;
    Ok(done.rows_affected() > 0)
}

/// Mark every `running` run `interrupted` (at start-up); returns how many.
pub async fn interrupt_running(db: impl SqliteExecutor<'_>) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "UPDATE cleanup_runs SET status = 'interrupted', \
         finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE status = 'running'",
    )
    .execute(db)
    .await
    .context("cannot mark the cleanup runs interrupted")?;
    Ok(done.rows_affected())
}
