//! The `cleanup_runs` table (one storage cleanup run per row) and the
//! queries the cleanup tools read.

use anyhow::Context;
use sqlx::{SqliteConnection, SqliteExecutor};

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

/// A media row by its bytes: the original plus its variants.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct MediaBytes {
    pub id: i64,
    pub path: String,
    pub original_name: String,
    pub variants: Option<String>,
    pub bytes: i64,
}

/// The `limit` largest media rows, counting the original and its variants
/// (from the `variants` JSON).
pub async fn largest_media(
    db: impl SqliteExecutor<'_>,
    limit: i64,
) -> anyhow::Result<Vec<MediaBytes>> {
    sqlx::query_as(
        "SELECT id, path, original_name, variants, size_bytes + COALESCE((\
             SELECT SUM(json_extract(v.value, '$.bytes')) FROM json_each(\
                 CASE WHEN json_valid(media.variants) THEN media.variants ELSE '[]' END) AS v\
         ), 0) AS bytes \
         FROM media ORDER BY bytes DESC, id DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(db)
    .await
    .context("cannot read the largest media")
}

/// An HTML post version by its stored bytes, with its post.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct VersionBytes {
    pub id: i64,
    pub post_id: i64,
    pub version: i64,
    pub size_bytes: i64,
    pub title: String,
    pub kind: String,
}

/// The `limit` largest HTML post versions.
pub async fn largest_versions(
    db: impl SqliteExecutor<'_>,
    limit: i64,
) -> anyhow::Result<Vec<VersionBytes>> {
    sqlx::query_as(
        "SELECT v.id, v.post_id, v.version, v.size_bytes, p.title, p.kind \
         FROM html_page_versions v JOIN posts p ON p.id = v.post_id \
         ORDER BY v.size_bytes DESC, v.id DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(db)
    .await
    .context("cannot read the largest HTML versions")
}

/// The free pages inside the database and the page size, in that order.
pub async fn free_pages(conn: &mut SqliteConnection) -> anyhow::Result<(i64, i64)> {
    let free: i64 = sqlx::query_scalar("PRAGMA freelist_count")
        .fetch_one(&mut *conn)
        .await
        .context("cannot read the free pages")?;
    let size: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(&mut *conn)
        .await
        .context("cannot read the page size")?;
    Ok((free, size))
}

/// Rebuild the database (`VACUUM`), then flush the WAL into the main
/// file and truncate it, so the space is given back to the disk. Run on
/// the write connection: no transaction may be open.
pub async fn vacuum(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    sqlx::query("VACUUM")
        .execute(&mut *conn)
        .await
        .context("VACUUM failed")?;
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&mut *conn)
        .await
        .context("cannot checkpoint after VACUUM")?;
    Ok(())
}
