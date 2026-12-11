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

/// The bytes of media row `m`: the original plus its variants (from the
/// `variants` JSON).
const MEDIA_BYTES: &str = "(m.size_bytes + COALESCE((\
     SELECT SUM(json_extract(v.value, '$.bytes')) FROM json_each(\
         CASE WHEN json_valid(m.variants) THEN m.variants ELSE '[]' END) AS v\
     ), 0))";

/// Media row `m` is used by a post: in a revision (any post, trashed or
/// not) or as a cover.
const MEDIA_USED: &str = "(EXISTS (SELECT 1 FROM post_media pm WHERE pm.media_id = m.id) \
     OR EXISTS (SELECT 1 FROM posts p WHERE p.cover_media_id = m.id))";

/// An unused media row (tool "Unused images").
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct UnusedMedia {
    pub id: i64,
    pub path: String,
    pub original_name: String,
    pub variants: Option<String>,
    pub bytes: i64,
}

/// The media rows no post uses (no `post_media` row, no cover) created
/// before `before` (the stored RFC 3339 form).
pub async fn unused_media(
    db: impl SqliteExecutor<'_>,
    before: &str,
) -> anyhow::Result<Vec<UnusedMedia>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT m.id, m.path, m.original_name, m.variants, {MEDIA_BYTES} AS bytes \
         FROM media m WHERE m.created_at < ? AND NOT {MEDIA_USED}"
    )))
    .bind(before)
    .fetch_all(db)
    .await
    .context("cannot list the unused media")
}

/// The bytes of [`unused_media`], in one aggregate.
pub async fn unused_media_bytes(db: impl SqliteExecutor<'_>, before: &str) -> anyhow::Result<i64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COALESCE(SUM({MEDIA_BYTES}), 0) FROM media m \
         WHERE m.created_at < ? AND NOT {MEDIA_USED}"
    )))
    .bind(before)
    .fetch_one(db)
    .await
    .context("cannot sum the unused media")
}

/// Delete media `id` if it still qualifies as unused (created before
/// `before`, no post uses it); returns its path, `None` when it does not
/// (or is gone). One statement: the check and the delete are atomic.
pub async fn delete_unused_before(
    db: impl SqliteExecutor<'_>,
    id: i64,
    before: &str,
) -> anyhow::Result<Option<String>> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "DELETE FROM media WHERE id = ? AND created_at < ? AND NOT EXISTS \
         (SELECT 1 FROM media m WHERE m.id = media.id AND {MEDIA_USED}) RETURNING path"
    )))
    .bind(id)
    .bind(before)
    .fetch_optional(db)
    .await
    .with_context(|| format!("cannot delete unused media {id}"))
}

/// A trashed post with what purging it frees.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct TrashedPost {
    pub id: i64,
    pub title: String,
    pub kind: String,
    pub deleted_at: String,
    /// Its HTML version files plus the media only it uses (in a revision
    /// or as its cover; no other post, trashed or not, uses them).
    pub bytes: i64,
}

/// The trashed posts `t` with their bytes (a `WHERE` may follow).
fn trashed_select() -> String {
    format!(
        "SELECT t.id, t.title, t.kind, t.deleted_at, \
           COALESCE((SELECT SUM(v.size_bytes) FROM html_page_versions v WHERE v.post_id = t.id), 0) \
           + COALESCE((SELECT SUM({MEDIA_BYTES}) FROM media m \
               WHERE (EXISTS (SELECT 1 FROM post_media pm WHERE pm.media_id = m.id AND pm.post_id = t.id) \
                      OR t.cover_media_id = m.id) \
                 AND NOT EXISTS (SELECT 1 FROM post_media pm WHERE pm.media_id = m.id AND pm.post_id <> t.id) \
                 AND NOT EXISTS (SELECT 1 FROM posts p WHERE p.cover_media_id = m.id AND p.id <> t.id)), 0) \
           AS bytes \
         FROM posts t WHERE t.deleted_at IS NOT NULL"
    )
}

/// Every trashed post, with its bytes.
pub async fn trashed_posts(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<TrashedPost>> {
    sqlx::query_as(sqlx::AssertSqlSafe(trashed_select()))
        .fetch_all(db)
        .await
        .context("cannot list the trashed posts")
}

/// Post `id` with its bytes, if it is in the trash.
pub async fn trashed_post(
    db: impl SqliteExecutor<'_>,
    id: i64,
) -> anyhow::Result<Option<TrashedPost>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} AND t.id = ?",
        trashed_select()
    )))
    .bind(id)
    .fetch_optional(db)
    .await
    .with_context(|| format!("cannot read trashed post {id}"))
}

/// What emptying the whole trash frees, in one aggregate: the HTML
/// versions of trashed posts plus the media only trashed posts use (in a
/// revision or as a cover; no live post uses them).
pub async fn trash_bytes(db: impl SqliteExecutor<'_>) -> anyhow::Result<i64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COALESCE((SELECT SUM(v.size_bytes) FROM html_page_versions v \
             JOIN posts p ON p.id = v.post_id WHERE p.deleted_at IS NOT NULL), 0) \
           + COALESCE((SELECT SUM({MEDIA_BYTES}) FROM media m \
             WHERE {TRASHED_ONLY}), 0)",
        TRASHED_ONLY = crate::repo::media::TRASHED_ONLY,
    )))
    .fetch_one(db)
    .await
    .context("cannot sum the trash")
}

/// Every media row's hash and stored path.
pub async fn media_names(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<(String, String)>> {
    sqlx::query_as("SELECT sha256, path FROM media")
        .fetch_all(db)
        .await
        .context("cannot list the media names")
}

/// The IDs of every HTML post, trashed or not.
pub async fn html_post_ids(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<i64>> {
    sqlx::query_scalar("SELECT id FROM posts WHERE kind = 'html'")
        .fetch_all(db)
        .await
        .context("cannot list the HTML posts")
}

/// Every stored HTML version: post ID and version number.
pub async fn version_keys(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<(i64, i64)>> {
    sqlx::query_as("SELECT post_id, version FROM html_page_versions")
        .fetch_all(db)
        .await
        .context("cannot list the HTML versions")
}

/// Whether post `id` exists and is an HTML post.
pub async fn html_post_exists(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM posts WHERE id = ? AND kind = 'html')")
        .bind(id)
        .fetch_one(db)
        .await
        .with_context(|| format!("cannot read post {id}"))
}

/// Whether version `version` of post `post_id` is stored.
pub async fn version_exists(
    db: impl SqliteExecutor<'_>,
    post_id: i64,
    version: i64,
) -> anyhow::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM html_page_versions WHERE post_id = ? AND version = ?)",
    )
    .bind(post_id)
    .bind(version)
    .fetch_one(db)
    .await
    .with_context(|| format!("cannot read version {version} of post {post_id}"))
}

/// Whether a media row has hash `sha256`.
pub async fn sha256_exists(db: impl SqliteExecutor<'_>, sha256: &str) -> anyhow::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM media WHERE sha256 = ?)")
        .bind(sha256)
        .fetch_one(db)
        .await
        .context("cannot read media by hash")
}
