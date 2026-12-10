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

/// Drop the references of post `post_id`, then delete the media rows it
/// used that no other post uses; returns the paths of the deleted rows.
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
             AND NOT EXISTS (SELECT 1 FROM post_media WHERE media_id = ?) RETURNING path",
        )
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
/// metadata (it is served as it is), else `failed`. Returns how many rows
/// changed; a closed row is not changed again.
pub async fn finish_exhausted(db: impl sqlx::SqliteExecutor<'_>) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "UPDATE media SET variants = COALESCE(variants, '[]'), \
         variant_error = CASE WHEN clean = 0 THEN 'clean' ELSE 'failed' END \
         WHERE variant_attempts >= ? \
         AND (variants IS NULL OR (clean = 0 AND variant_error IS NOT 'clean'))",
    )
    .bind(MAX_VARIANT_ATTEMPTS)
    .execute(db)
    .await
    .context("cannot close media out of attempts")?;
    Ok(done.rows_affected())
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
