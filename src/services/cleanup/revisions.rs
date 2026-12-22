//! Tool "Old revisions": per post not in the trash, what goes past the
//! [`KEEP`] newest.
//!
//! - **Text posts:** manual revisions past the [`KEEP`] newest manual ones;
//!   never the current revision, never the autosave.
//! - **HTML posts:** versions past the [`KEEP`] newest; never the live one.
//!   Their folders are removed after the commit.
//!
//! The preview lists posts (key = post ID) with how many revisions or
//! versions go and ≈ their bytes (text bytes, or the versions'
//! `size_bytes`). The run works the set out again in the delete statements
//! themselves, then records the post's media references again from what
//! is left plus the cover ([`media::recompute_refs`]): images freed that
//! way are not deleted; the "Unused images" tool offers them. Trashed
//! posts are left to "Empty trash".

use crate::db::Db;
use crate::repo;
use crate::services::{html_posts, media};

use super::{CleanupSource, Item, Outcome, Preview, Tool};

/// How many manual revisions (text) or versions (HTML) each post keeps,
/// besides its current one (and a text post's autosave).
pub const KEEP: i64 = 10;

/// Every post with something to prune, largest first, all ticked.
pub async fn preview(state: &impl CleanupSource) -> Result<Preview, crate::services::ServiceError> {
    let db = state.cleanup_parts().db;
    let items = repo::revisions::prunable_posts(&db.read, KEEP)
        .await?
        .into_iter()
        .map(|post| {
            let one = post.count == 1;
            Item {
                key: post.id.to_string(),
                label: post.title,
                bytes: u64::try_from(post.bytes).unwrap_or(0),
                ticked: true,
                tickable: true,
                note: Some(
                    match (post.kind == "html", one) {
                        (true, true) => "storage.versions_note_one",
                        (true, false) => "storage.versions_note",
                        (false, true) => "storage.revisions_note_one",
                        (false, false) => "storage.revisions_note",
                    }
                    .into(),
                ),
                count: Some(u64::try_from(post.count).unwrap_or(0)),
                used_by: Vec::new(),
                thumb: None,
                when: None,
                resize: None,
            }
        })
        .collect();
    Ok(Preview::new(Tool::Revisions, items))
}

/// What pruning every post frees (one SQL aggregate). Also the Storage
/// page's "old revisions" part.
pub async fn estimate(state: &impl CleanupSource) -> Result<u64, crate::services::ServiceError> {
    Ok(bytes(state.cleanup_parts().db).await?.total())
}

/// What pruning every post frees, by where it is stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Prunable {
    /// Revision text, inside the database.
    pub text: u64,
    /// Version folders, under `pages/`.
    pub html: u64,
}

impl Prunable {
    pub fn total(self) -> u64 {
        self.text.saturating_add(self.html)
    }
}

/// [`estimate`] from the database alone, split by where it is stored.
pub(crate) async fn bytes(db: &Db) -> anyhow::Result<Prunable> {
    let (text, html) = repo::revisions::prunable_bytes(&db.read, KEEP).await?;
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    Ok(Prunable {
        text: n(text),
        html: n(html),
    })
}

/// Prune post `key` as the rule stands now: skipped when it is gone, in
/// the trash, or has nothing past the rule any more.
pub async fn run_one(state: &impl CleanupSource, key: &str) -> anyhow::Result<Outcome> {
    let Ok(id) = key.parse::<i64>() else {
        return Ok(Outcome::Skipped);
    };
    let parts = state.cleanup_parts();
    let mut tx = parts.db.write.begin().await?;
    let Some(post) = repo::posts::find(&mut *tx, id).await? else {
        return Ok(Outcome::Skipped);
    };
    if post.deleted_at.is_some() {
        return Ok(Outcome::Skipped);
    }
    let (revisions, text_bytes) = repo::revisions::delete_old(&mut tx, id, KEEP).await?;
    let versions = repo::html_posts::delete_old(&mut tx, id, KEEP).await?;
    if revisions == 0 && versions.is_empty() {
        return Ok(Outcome::Skipped);
    }
    media::recompute_refs(&mut tx, id).await?;
    tx.commit().await?;

    let version_bytes: u64 = versions
        .iter()
        .map(|(_, size)| u64::try_from(*size).unwrap_or(0))
        .sum();
    let numbers = versions.into_iter().map(|(n, _)| n).collect();
    html_posts::remove_version_files(&parts.pages_dir, id, numbers).await;
    Ok(Outcome::Done {
        freed: text_bytes.saturating_add(version_bytes),
    })
}
