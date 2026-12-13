//! The `media` and `post_media` tables: stored images and the posts that
//! use them.

use anyhow::Context;
use sqlx::SqliteConnection;

/// What [`insert_or_get`] writes.
pub struct NewMedia<'a> {
    pub sha256: &'a str,
    pub path: &'a str,
    pub mime: &'a str,
    pub size_bytes: i64,
    pub width: i64,
    pub height: i64,
    pub original_name: &'a str,
    pub uploaded_by: Option<i64>,
    /// Whether the stored file has had its metadata removed (every new
    /// upload); `false` leaves it to the media job.
    pub clean: bool,
}

/// Insert a media row, or keep the one with the same `sha256`; returns
/// the row's ID either way. An existing row is not changed.
pub async fn insert_or_get(
    conn: &mut SqliteConnection,
    media: &NewMedia<'_>,
) -> anyhow::Result<i64> {
    sqlx::query(
        "INSERT INTO media (sha256, path, mime, size_bytes, width, height, original_name, uploaded_by, clean) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(sha256) DO NOTHING",
    )
    .bind(media.sha256)
    .bind(media.path)
    .bind(media.mime)
    .bind(media.size_bytes)
    .bind(media.width)
    .bind(media.height)
    .bind(media.original_name)
    .bind(media.uploaded_by)
    .bind(media.clean)
    .execute(&mut *conn)
    .await
    .with_context(|| format!("cannot store media {}", media.path))?;
    sqlx::query_scalar("SELECT id FROM media WHERE sha256 = ?")
        .bind(media.sha256)
        .fetch_one(&mut *conn)
        .await
        .with_context(|| format!("cannot read media {}", media.path))
}

/// Whether a media row is stored at `path`.
pub async fn path_in_use(db: impl sqlx::SqliteExecutor<'_>, path: &str) -> anyhow::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM media WHERE path = ?)")
        .bind(path)
        .fetch_one(db)
        .await
        .with_context(|| format!("cannot read media {path}"))
}

/// Whether media row `id` exists.
pub async fn exists(db: impl sqlx::SqliteExecutor<'_>, id: i64) -> anyhow::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM media WHERE id = ?)")
        .bind(id)
        .fetch_one(db)
        .await
        .with_context(|| format!("cannot read media {id}"))
}

/// Record that post `post_id` uses media row `media_id` (kept if there).
pub async fn add_ref(
    db: impl sqlx::SqliteExecutor<'_>,
    post_id: i64,
    media_id: i64,
) -> anyhow::Result<()> {
    sqlx::query("INSERT OR IGNORE INTO post_media (post_id, media_id) VALUES (?, ?)")
        .bind(post_id)
        .bind(media_id)
        .execute(db)
        .await
        .with_context(|| format!("cannot record media {media_id} of post {post_id}"))?;
    Ok(())
}

/// Record that post `post_id` uses the media rows stored at `paths`;
/// paths without a row are ignored, references already there kept.
pub async fn add_refs(
    conn: &mut SqliteConnection,
    post_id: i64,
    paths: &[String],
) -> anyhow::Result<()> {
    for path in paths {
        sqlx::query(
            "INSERT OR IGNORE INTO post_media (post_id, media_id) \
             SELECT ?, id FROM media WHERE path = ?",
        )
        .bind(post_id)
        .bind(path)
        .execute(&mut *conn)
        .await
        .with_context(|| format!("cannot record media of post {post_id}"))?;
    }
    Ok(())
}

/// Drop every reference of post `post_id` (to be recorded again).
pub async fn clear_refs(conn: &mut SqliteConnection, post_id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM post_media WHERE post_id = ?")
        .bind(post_id)
        .execute(&mut *conn)
        .await
        .with_context(|| format!("cannot clear the media of post {post_id}"))?;
    Ok(())
}

/// Drop the references of post `post_id`, then delete the media rows it
/// used that no other post uses (in a revision or as its cover); returns
/// the paths of the deleted rows.
pub async fn release_post(
    conn: &mut SqliteConnection,
    post_id: i64,
) -> anyhow::Result<Vec<String>> {
    let used: Vec<i64> =
        sqlx::query_scalar("DELETE FROM post_media WHERE post_id = ? RETURNING media_id")
            .bind(post_id)
            .fetch_all(&mut *conn)
            .await
            .with_context(|| format!("cannot release media of post {post_id}"))?;
    let mut removed = Vec::new();
    for media_id in used {
        let path: Option<String> = sqlx::query_scalar(
            "DELETE FROM media WHERE id = ? \
             AND NOT EXISTS (SELECT 1 FROM post_media WHERE media_id = ?) \
             AND NOT EXISTS (SELECT 1 FROM posts WHERE cover_media_id = ?) RETURNING path",
        )
        .bind(media_id)
        .bind(media_id)
        .bind(media_id)
        .fetch_optional(&mut *conn)
        .await
        .with_context(|| format!("cannot delete media {media_id}"))?;
        removed.extend(path);
    }
    removed.sort();
    Ok(removed)
}

/// How many times the media job may start on one row: a row whose
/// processing crashed the process (attempt counted, nothing written) is
/// left alone after that.
pub const MAX_VARIANT_ATTEMPTS: i64 = 3;

/// A row the media job still has work on.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PendingMedia {
    pub id: i64,
    /// `aa/<sha256>.<ext>` under the media folder.
    pub path: String,
    pub mime: String,
    /// The file has had its metadata removed.
    pub clean: bool,
    /// `variants` is set already (only the cleaning is left).
    pub has_variants: bool,
}

/// The oldest row without variants or not yet cleaned, that has had fewer
/// than [`MAX_VARIANT_ATTEMPTS`] attempts.
pub async fn next_pending(
    db: impl sqlx::SqliteExecutor<'_>,
) -> anyhow::Result<Option<PendingMedia>> {
    sqlx::query_as(
        "SELECT id, path, mime, clean, variants IS NOT NULL AS has_variants FROM media \
         WHERE (variants IS NULL OR clean = 0) AND variant_attempts < ? \
         ORDER BY id LIMIT 1",
    )
    .bind(MAX_VARIANT_ATTEMPTS)
    .fetch_optional(db)
    .await
    .context("cannot read pending media")
}

/// Close the rows that used up their attempts: `variants` becomes `[]`
/// when still NULL, and `variant_error` `clean` when the file still has its
/// metadata (it is served as it is), else `failed` (also for a file that
/// was missing, see [`mark_missing`]). Returns how many rows changed; a
/// closed row is not changed again.
pub async fn finish_exhausted(db: impl sqlx::SqliteExecutor<'_>) -> anyhow::Result<u64> {
    let done = sqlx::query(FINISH_EXHAUSTED)
        .bind(MAX_VARIANT_ATTEMPTS)
        .execute(db)
        .await
        .context("cannot close media out of attempts")?;
    Ok(done.rows_affected())
}

/// How many images still wait for the media job (variants or cleaning).
pub async fn pending_count(db: impl sqlx::SqliteExecutor<'_>) -> anyhow::Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM media WHERE variants IS NULL OR clean = 0")
        .fetch_one(db)
        .await
        .context("cannot count pending media")
}

/// The statement of [`finish_exhausted`]. The `variants IS NULL OR
/// clean = 0` term repeats the `media_pending` index's condition word for
/// word, so SQLite reads that (small) index instead of every row.
const FINISH_EXHAUSTED: &str = "UPDATE media SET variants = COALESCE(variants, '[]'), \
     variant_error = CASE WHEN clean = 0 AND variant_error IS NOT 'failed' \
     THEN 'clean' ELSE 'failed' END \
     WHERE (variants IS NULL OR clean = 0) AND variant_attempts >= ? \
     AND (variants IS NULL OR (clean = 0 AND variant_error IS NOT 'clean' \
     AND variant_error IS NOT 'failed'))";

/// The file of media `id` was missing: `variant_error` becomes `failed`
/// until a later attempt stores something, so a row closed out of attempts
/// says `failed`, not `clean` (there is no file to serve as it is).
pub async fn mark_missing(db: impl sqlx::SqliteExecutor<'_>, id: i64) -> anyhow::Result<()> {
    sqlx::query("UPDATE media SET variant_error = 'failed' WHERE id = ?")
        .bind(id)
        .execute(db)
        .await
        .with_context(|| format!("cannot mark media {id} missing"))?;
    Ok(())
}

/// Store the displayed size of media `id` (a file that could not be
/// cleaned keeps its bytes, but its size is read again); `false` when the
/// row is gone.
pub async fn set_size(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
    width: i64,
    height: i64,
) -> anyhow::Result<bool> {
    let done = sqlx::query("UPDATE media SET width = ?, height = ? WHERE id = ?")
        .bind(width)
        .bind(height)
        .bind(id)
        .execute(db)
        .await
        .with_context(|| format!("cannot store the size of media {id}"))?;
    Ok(done.rows_affected() > 0)
}

/// Count an attempt on media `id` (before the work starts, so a crash
/// counts too).
pub async fn bump_attempt(db: impl sqlx::SqliteExecutor<'_>, id: i64) -> anyhow::Result<()> {
    sqlx::query("UPDATE media SET variant_attempts = variant_attempts + 1 WHERE id = ?")
        .bind(id)
        .execute(db)
        .await
        .with_context(|| format!("cannot count an attempt on media {id}"))?;
    Ok(())
}

/// Store the variants JSON of media `id` and why there are none (`error`);
/// `false` when the row is gone.
pub async fn set_variants(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
    json: &str,
    error: Option<&str>,
) -> anyhow::Result<bool> {
    let done = sqlx::query("UPDATE media SET variants = ?, variant_error = ? WHERE id = ?")
        .bind(json)
        .bind(error)
        .bind(id)
        .execute(db)
        .await
        .with_context(|| format!("cannot store the variants of media {id}"))?;
    Ok(done.rows_affected() > 0)
}

/// Mark the file of media `id` as cleaned, with its displayed size and
/// its new size in bytes; `false` when the row is gone.
pub async fn set_clean(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
    width: i64,
    height: i64,
    size_bytes: i64,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE media SET clean = 1, width = ?, height = ?, size_bytes = ? WHERE id = ?",
    )
    .bind(width)
    .bind(height)
    .bind(size_bytes)
    .bind(id)
    .execute(db)
    .await
    .with_context(|| format!("cannot mark media {id} clean"))?;
    Ok(done.rows_affected() > 0)
}

/// What the public pages need of a media row to write `<img>` attributes.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct MediaRow {
    pub path: String,
    /// Displayed (oriented) size.
    pub width: i64,
    pub height: i64,
    /// JSON `[{"w":…,"h":…,"bytes":…}]`; NULL until processed.
    pub variants: Option<String>,
}

/// The rows stored at `paths`, by path; paths without a row are absent.
pub async fn by_paths(
    db: impl sqlx::SqliteExecutor<'_>,
    paths: &[String],
) -> anyhow::Result<std::collections::HashMap<String, MediaRow>> {
    if paths.is_empty() {
        return Ok(Default::default());
    }
    let json = serde_json::to_string(paths).context("cannot list media paths")?;
    let query = sqlx::query_as::<_, MediaRow>(
        "SELECT path, width, height, variants FROM media \
         WHERE path IN (SELECT value FROM json_each(?))",
    )
    .bind(json);
    let rows = query
        .fetch_all(db)
        .await
        .context("cannot read media by path")?;
    Ok(rows.into_iter().map(|r| (r.path.clone(), r)).collect())
}

/// SQL condition: the media row `m` is used by a post (a reference from
/// any revision, trashed posts included, or a cover). The library queries
/// below (and the cleanup tools' in `repo::cleanup`) are built from this
/// and other constant fragments only; values are always bound.
pub(crate) const USED: &str = "(EXISTS (SELECT 1 FROM post_media pm WHERE pm.media_id = m.id) \
     OR EXISTS (SELECT 1 FROM posts p WHERE p.cover_media_id = m.id))";

/// A media row as the library shows it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct LibraryRow {
    pub id: i64,
    pub path: String,
    pub mime: String,
    pub size_bytes: i64,
    pub width: i64,
    pub height: i64,
    pub original_name: String,
    pub alt: String,
    pub created_at: String,
    pub variants: Option<String>,
    pub variant_error: Option<String>,
    pub clean: bool,
    /// Who uploaded it first; `None` for rows from before users were kept.
    pub uploaded_by: Option<i64>,
    /// Used by at least one post.
    pub used: bool,
}

/// Which rows a library query returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Usage {
    All,
    Used,
    Unused,
}

fn library_where(usage: Usage, pattern: Option<&str>) -> String {
    let mut conds = Vec::new();
    match usage {
        Usage::All => {}
        Usage::Used => conds.push(USED.to_string()),
        Usage::Unused => conds.push(format!("NOT {USED}")),
    }
    if pattern.is_some() {
        conds
            .push("(m.original_name LIKE ?1 ESCAPE '\\' OR m.alt LIKE ?1 ESCAPE '\\')".to_string());
    }
    if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    }
}

/// The rows matching `usage` and the `LIKE` `pattern` (on the file name or
/// the alt text), newest first.
pub async fn list(
    db: impl sqlx::SqliteExecutor<'_>,
    usage: Usage,
    pattern: Option<&str>,
    limit: i64,
    offset: i64,
) -> anyhow::Result<Vec<LibraryRow>> {
    let sql = format!(
        "SELECT m.id, m.path, m.mime, m.size_bytes, m.width, m.height, m.original_name, m.alt, \
         m.created_at, m.variants, m.variant_error, m.clean, m.uploaded_by, {USED} AS used \
         FROM media m {} ORDER BY m.created_at DESC, m.id DESC LIMIT ?2 OFFSET ?3",
        library_where(usage, pattern)
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(pattern.unwrap_or_default())
        .bind(limit)
        .bind(offset)
        .fetch_all(db)
        .await
        .context("cannot list media")
}

/// How many rows [`list`] has in all.
pub async fn count(
    db: impl sqlx::SqliteExecutor<'_>,
    usage: Usage,
    pattern: Option<&str>,
) -> anyhow::Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM media m {}",
        library_where(usage, pattern)
    );
    let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql));
    if let Some(pattern) = pattern {
        query = query.bind(pattern);
    }
    query.fetch_one(db).await.context("cannot count media")
}

/// The row `id`, if any.
pub async fn library_row(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
) -> anyhow::Result<Option<LibraryRow>> {
    let sql = format!(
        "SELECT m.id, m.path, m.mime, m.size_bytes, m.width, m.height, m.original_name, m.alt, \
         m.created_at, m.variants, m.variant_error, m.clean, m.uploaded_by, {USED} AS used \
         FROM media m WHERE m.id = ?"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(db)
        .await
        .with_context(|| format!("cannot read media {id}"))
}

/// The number of rows and their bytes on disk: the stored files plus the
/// variants listed in their JSON.
pub async fn totals(db: impl sqlx::SqliteExecutor<'_>) -> anyhow::Result<(i64, i64)> {
    sqlx::query_as(
        "SELECT COUNT(*), \
         COALESCE(SUM(size_bytes), 0) + COALESCE((SELECT SUM(json_extract(v.value, '$.bytes')) \
           FROM media, json_each(CASE WHEN json_valid(media.variants) \
             THEN media.variants ELSE '[]' END) v), 0) \
         FROM media",
    )
    .fetch_one(db)
    .await
    .context("cannot total media")
}

/// A post that uses a media row.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct UsedBy {
    pub id: i64,
    pub title: String,
    pub kind: String,
}

/// Up to `limit` posts using media `id` (most recently updated first) and
/// how many there are in all.
pub async fn used_by(
    conn: &mut SqliteConnection,
    id: i64,
    author_id: Option<i64>,
    limit: i64,
) -> anyhow::Result<(Vec<UsedBy>, i64)> {
    const USERS: &str = "SELECT post_id FROM post_media WHERE media_id = ?1 \
         UNION SELECT id FROM posts WHERE cover_media_id = ?1";
    const FILTER: &str = "(?2 IS NULL OR author_id = ?2)";
    let posts = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, title, kind FROM posts WHERE id IN ({USERS}) AND {FILTER} \
         ORDER BY updated_at DESC, id DESC LIMIT ?3"
    )))
    .bind(id)
    .bind(author_id)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("cannot read the posts using media {id}"))?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM posts WHERE id IN ({USERS}) AND {FILTER}"
    )))
    .bind(id)
    .bind(author_id)
    .fetch_one(&mut *conn)
    .await
    .with_context(|| format!("cannot count the posts using media {id}"))?;
    Ok((posts, total))
}

/// Set the alt text of media `id`; `false` when there is no such row.
pub async fn set_alt(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
    alt: &str,
) -> anyhow::Result<bool> {
    let done = sqlx::query("UPDATE media SET alt = ? WHERE id = ?")
        .bind(alt)
        .bind(id)
        .execute(db)
        .await
        .with_context(|| format!("cannot save the alt text of media {id}"))?;
    Ok(done.rows_affected() > 0)
}

/// Whether the row with `sha256` exists; its ID if so.
pub async fn id_by_sha256(
    db: impl sqlx::SqliteExecutor<'_>,
    sha256: &str,
) -> anyhow::Result<Option<i64>> {
    sqlx::query_scalar("SELECT id FROM media WHERE sha256 = ?")
        .bind(sha256)
        .fetch_optional(db)
        .await
        .context("cannot read media by hash")
}

/// Delete media `id` unless a post uses it ([`USED`]) and, with `before`
/// (the stored RFC 3339 form), only when it was created before then;
/// returns its path, or `None` when it was kept (or gone: check with
/// [`library_row`] first). One statement: the check and the delete are
/// atomic.
pub async fn delete_unused(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
    before: Option<&str>,
) -> anyhow::Result<Option<String>> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "DELETE FROM media WHERE id = ?1 AND (?2 IS NULL OR created_at < ?2) AND NOT EXISTS \
         (SELECT 1 FROM media m WHERE m.id = media.id AND {USED}) RETURNING path"
    )))
    .bind(id)
    .bind(before)
    .fetch_optional(db)
    .await
    .with_context(|| format!("cannot delete media {id}"))
}

/// A media row as the "Recompress large originals" tool reads it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Recompressible {
    pub id: i64,
    pub path: String,
    pub mime: String,
    pub size_bytes: i64,
    /// Displayed (oriented) size.
    pub width: i64,
    pub height: i64,
    pub original_name: String,
    pub variants: Option<String>,
    /// Its metadata was removed (the media job may still rewrite the file
    /// and its size while it is `false`).
    pub clean: bool,
    pub recompressed_at: Option<String>,
}

/// The JPEG, PNG and WebP rows wider than `min_width` or larger than
/// `min_bytes`, from their columns (the tool checks each file's header),
/// not recompressed before (once is enough: encoding the result again
/// would only lose quality) and already cleaned (the media job is done
/// rewriting the file).
pub async fn recompress_candidates(
    db: impl sqlx::SqliteExecutor<'_>,
    min_width: i64,
    min_bytes: i64,
) -> anyhow::Result<Vec<Recompressible>> {
    sqlx::query_as(
        "SELECT id, path, mime, size_bytes, width, height, original_name, variants, clean, \
         recompressed_at FROM media \
         WHERE mime IN ('image/jpeg', 'image/png', 'image/webp') \
         AND (width > ? OR size_bytes > ?) AND recompressed_at IS NULL AND clean = 1",
    )
    .bind(min_width)
    .bind(min_bytes)
    .fetch_all(db)
    .await
    .context("cannot list the images to recompress")
}

/// Media row `id` as [`recompress_candidates`] reads it, whatever its
/// size or state (the caller checks `clean` and `recompressed_at`).
pub async fn recompressible(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
) -> anyhow::Result<Option<Recompressible>> {
    sqlx::query_as(
        "SELECT id, path, mime, size_bytes, width, height, original_name, variants, clean, \
         recompressed_at FROM media \
         WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .with_context(|| format!("cannot read media {id}"))
}

/// Record that the file of media `id` (still at `path`) was recompressed
/// at `at` (the stored RFC 3339 form): its displayed size, its bytes, and
/// `clean` (the new file has no metadata but its colour profile).
/// `sha256` and `path` stay. `false` when the row is gone (or moved).
pub async fn set_recompressed(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
    path: &str,
    (width, height): (i64, i64),
    size_bytes: i64,
    at: &str,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE media SET size_bytes = ?, width = ?, height = ?, recompressed_at = ?, clean = 1 \
         WHERE id = ? AND path = ?",
    )
    .bind(size_bytes)
    .bind(width)
    .bind(height)
    .bind(at)
    .bind(id)
    .bind(path)
    .execute(db)
    .await
    .with_context(|| format!("cannot record the recompression of media {id}"))?;
    Ok(done.rows_affected() > 0)
}

/// Correct the row of a clean, not yet recompressed media `id` (still at
/// `path`) to its file: displayed size and bytes, as read from the file.
/// With `recompressed_at` the file is marked recompressed too (it was
/// replaced by a run whose row update was lost). `false` when no row
/// matched.
pub async fn sync_to_file(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
    path: &str,
    (width, height): (i64, i64),
    size_bytes: i64,
    recompressed_at: Option<&str>,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE media SET size_bytes = ?, width = ?, height = ?, \
         recompressed_at = COALESCE(?, recompressed_at) \
         WHERE id = ? AND path = ? AND clean = 1 AND recompressed_at IS NULL",
    )
    .bind(size_bytes)
    .bind(width)
    .bind(height)
    .bind(recompressed_at)
    .bind(id)
    .bind(path)
    .execute(db)
    .await
    .with_context(|| format!("cannot correct the size of media {id}"))?;
    Ok(done.rows_affected() > 0)
}

/// Media row `m` is used only by trashed posts: some trashed post uses it
/// (in a revision or as its cover), no live post does.
pub(crate) const TRASHED_ONLY: &str = "(EXISTS (SELECT 1 FROM post_media pm JOIN posts p ON p.id = pm.post_id \
                  WHERE pm.media_id = m.id AND p.deleted_at IS NOT NULL) \
       OR EXISTS (SELECT 1 FROM posts p \
                  WHERE p.cover_media_id = m.id AND p.deleted_at IS NOT NULL)) \
     AND NOT EXISTS (SELECT 1 FROM post_media pm JOIN posts p ON p.id = pm.post_id \
                     WHERE pm.media_id = m.id AND p.deleted_at IS NULL) \
     AND NOT EXISTS (SELECT 1 FROM posts p \
                     WHERE p.cover_media_id = m.id AND p.deleted_at IS NULL)";

/// Paths of the images that only trashed posts use: some trashed post
/// uses each (as an image or as its cover), no live post does.
pub async fn trashed_only_paths(db: impl sqlx::SqliteExecutor<'_>) -> anyhow::Result<Vec<String>> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT m.path FROM media m WHERE {TRASHED_ONLY}"
    )))
    .fetch_all(db)
    .await
    .context("cannot list the images of trashed posts")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

    #[tokio::test]
    async fn closing_exhausted_rows_reads_the_pending_index() {
        let (_dir, db) = test_db().await;
        use sqlx::Row;
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {FINISH_EXHAUSTED}"
        )))
        .bind(MAX_VARIANT_ATTEMPTS)
        .fetch_all(&db.read)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect();
        assert!(plan.iter().any(|d| d.contains("media_pending")), "{plan:?}");
    }

    #[tokio::test]
    async fn cover_lookups_read_the_cover_index() {
        let (_dir, db) = test_db().await;
        use sqlx::Row;
        for condition in [USED, TRASHED_ONLY] {
            let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
                "EXPLAIN QUERY PLAN SELECT m.id FROM media m WHERE {condition}"
            )))
            .fetch_all(&db.read)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect();
            assert!(plan.iter().any(|d| d.contains("posts_cover")), "{plan:?}");
            assert!(!plan.iter().any(|d| d == "SCAN p"), "{plan:?}");
        }
    }
}
