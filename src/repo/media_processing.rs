//! Work on the stored files: the media job's queue (variants, metadata
//! removal, attempts) and the "Recompress large originals" tool.

use anyhow::Context;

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
}
