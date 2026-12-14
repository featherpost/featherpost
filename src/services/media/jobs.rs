//! The media job's view of the `media` table (`jobs::media_variants`).

use crate::db::Db;
use crate::repo::media as repo;

pub(crate) use crate::repo::media::PendingMedia;

/// The next row with work left, oldest first (see `repo::media::next_pending`).
pub(crate) async fn next_pending(db: &Db) -> anyhow::Result<Option<PendingMedia>> {
    repo::next_pending(&db.read).await
}

/// Close the rows out of attempts (`[]`, `failed` or `clean`).
pub(crate) async fn finish_exhausted(db: &Db) -> anyhow::Result<u64> {
    repo::finish_exhausted(&db.write).await
}

/// Count an attempt on media `id`, before the work starts.
pub(crate) async fn bump_attempt(db: &Db, id: i64) -> anyhow::Result<()> {
    repo::bump_attempt(&db.write, id).await
}

/// Store the variants JSON of media `id`, or `[]` and why; `false`
/// when the row is gone.
pub(crate) async fn set_variants(
    db: &Db,
    id: i64,
    json: &str,
    error: Option<&str>,
) -> anyhow::Result<bool> {
    repo::set_variants(&db.write, id, json, error).await
}

/// The file of media `id` was missing (see `repo::media::mark_missing`).
pub(crate) async fn mark_missing(db: &Db, id: i64) -> anyhow::Result<()> {
    repo::mark_missing(&db.write, id).await
}

/// Store the displayed size of media `id`; `false` when the row is gone.
pub(crate) async fn set_size(
    db: &Db,
    id: i64,
    (width, height): (u32, u32),
) -> anyhow::Result<bool> {
    repo::set_size(&db.write, id, width.into(), height.into()).await
}

/// Mark media `id` clean with its displayed size and file size;
/// `false` when the row is gone.
pub(crate) async fn set_clean(
    db: &Db,
    id: i64,
    (width, height): (u32, u32),
    size_bytes: u64,
) -> anyhow::Result<bool> {
    let size = i64::try_from(size_bytes)?;
    repo::set_clean(&db.write, id, width.into(), height.into(), size).await
}
