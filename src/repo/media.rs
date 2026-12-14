//! The `media` and `post_media` tables: stored images and the posts that
//! use them. The media job's queue and the recompression tool are in
//! `media_processing.rs`, the library's queries in `media_library.rs`;
//! both are re-exported here, so every query is `repo::media::…`.

use anyhow::Context;
use sqlx::SqliteConnection;

pub use super::media_library::{
    LibraryRow, Usage, UsedBy, count, delete_unused, library_row, list, totals, trashed_only_paths,
    used_by,
};
pub(crate) use super::media_library::{TRASHED_ONLY, USED};
pub use super::media_processing::{
    MAX_VARIANT_ATTEMPTS, PendingMedia, Recompressible, bump_attempt, finish_exhausted,
    mark_missing, next_pending, pending_count, recompress_candidates, recompressible, set_clean,
    set_recompressed, set_size, set_variants, sync_to_file,
};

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
