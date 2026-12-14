//! Tool "Unused images": media rows no post uses (no `post_media` row, no
//! cover) created more than [`MIN_AGE`] ago. The age protects an image
//! just uploaded in the editor whose post is not saved yet.
//!
//! The run deletes the row, the original and its variants, as the library
//! delete does, but without its per-item audit (the run's one
//! `storage.unused_images` entry covers it). The rule is checked again in
//! the delete statement itself (`repo::media::delete_unused`, the library
//! delete's own statement, with the age cutoff).

use std::path::Path;

use crate::render::media_url::{media_url, variant_path};
use crate::repo;
use crate::services::library::Variant;
use crate::services::media;

use super::{CleanupSource, Item, Outcome, Preview, Tool};

/// How old an image must be before it is offered.
pub const MIN_AGE: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

/// The stored form of "created before this counts".
fn cutoff() -> String {
    crate::db::timestamp(jiff::Timestamp::now() - MIN_AGE)
}

/// Every unused image, largest first, all ticked.
pub async fn preview(state: &impl CleanupSource) -> Result<Preview, crate::services::ServiceError> {
    let db = state.cleanup_parts().db;
    let rows = repo::cleanup::unused_media(&db.read, &cutoff()).await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let variants: Vec<Variant> = row
                .variants
                .as_deref()
                .and_then(|json| serde_json::from_str(json).ok())
                .unwrap_or_default();
            let thumb = variants.iter().min_by_key(|v| v.w).map_or_else(
                || media_url(&row.path),
                |v| media_url(&variant_path(&row.path, v.w)),
            );
            Item {
                key: row.id.to_string(),
                label: row.original_name,
                bytes: u64::try_from(row.bytes).unwrap_or(0),
                ticked: true,
                tickable: true,
                note: None,
                count: None,
                used_by: Vec::new(),
                thumb: Some(thumb),
                when: None,
                resize: None,
            }
        })
        .collect();
    Ok(Preview::new(Tool::UnusedImages, items))
}

/// What deleting every unused image frees (one SQL aggregate).
pub async fn estimate(state: &impl CleanupSource) -> Result<u64, crate::services::ServiceError> {
    let db = state.cleanup_parts().db;
    let bytes = repo::cleanup::unused_media_bytes(&db.read, &cutoff()).await?;
    Ok(u64::try_from(bytes).unwrap_or(0))
}

/// Delete image `key` if it is still unused and old enough; freed is what
/// its files took on disk. Skipped when a post uses it now, or it is gone.
pub async fn run_one(state: &impl CleanupSource, key: &str) -> anyhow::Result<Outcome> {
    let Ok(id) = key.parse::<i64>() else {
        return Ok(Outcome::Skipped);
    };
    let parts = state.cleanup_parts();
    let Some(path) = repo::media::delete_unused(&parts.db.write, id, Some(&cutoff())).await? else {
        return Ok(Outcome::Skipped);
    };
    let freed = files_bytes(&parts.media_dir, &path).await;
    media::remove_unused_files(parts.db, &parts.media_dir, vec![path]).await;
    Ok(Outcome::Done { freed })
}

/// The bytes the original at `path` and its variants take on disk.
async fn files_bytes(media_dir: &Path, path: &str) -> u64 {
    let mut total = 0u64;
    for file in media::files_of(path) {
        if let Ok(meta) = tokio::fs::symlink_metadata(media_dir.join(file)).await
            && meta.is_file()
        {
            total = total.saturating_add(meta.len());
        }
    }
    total
}
