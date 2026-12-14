//! Tool "Empty trash": every trashed post with its title, when it was
//! trashed and its size (its HTML version files plus the images only it
//! uses, covers included). Posts trashed more than [`TICK_AFTER`] ago are
//! ticked. The run purges each post with `services::posts::purge` (which
//! writes its own `post.purged` entry); a post no longer in the trash is
//! skipped.

use crate::repo;
use crate::services::ServiceError;
use crate::services::posts;

use super::{CleanupSource, Item, Outcome, Preview, Tool};

/// Trashed longer than this: ticked when the preview opens.
pub const TICK_AFTER: jiff::SignedDuration = jiff::SignedDuration::from_hours(30 * 24);

/// Every trashed post, largest first.
pub async fn preview(state: &impl CleanupSource) -> Result<Preview, crate::services::ServiceError> {
    let db = state.cleanup_parts().db;
    let cutoff = crate::db::timestamp(jiff::Timestamp::now() - TICK_AFTER);
    let items = repo::cleanup::trashed_posts(&db.read)
        .await?
        .into_iter()
        .map(|post| Item {
            key: post.id.to_string(),
            label: post.title,
            bytes: u64::try_from(post.bytes).unwrap_or(0),
            // Both in the stored RFC 3339 form: compared as text.
            ticked: post.deleted_at < cutoff,
            tickable: true,
            note: Some(if post.kind == "html" {
                "storage.trashed_html".into()
            } else {
                "storage.trashed".into()
            }),
            count: None,
            used_by: Vec::new(),
            thumb: None,
            when: Some(post.deleted_at),
            resize: None,
        })
        .collect();
    Ok(Preview::new(Tool::Trash, items))
}

/// What emptying the whole trash frees (one SQL aggregate): the versions
/// of trashed HTML posts and the images only trashed posts use.
pub async fn estimate(state: &impl CleanupSource) -> Result<u64, crate::services::ServiceError> {
    let db = state.cleanup_parts().db;
    let bytes = repo::cleanup::trash_bytes(&db.read).await?;
    Ok(u64::try_from(bytes).unwrap_or(0))
}

/// Purge post `key` if it is still in the trash, as `actor`.
pub async fn run_one(
    state: &impl CleanupSource,
    key: &str,
    actor: Option<i64>,
) -> anyhow::Result<Outcome> {
    let Ok(id) = key.parse::<i64>() else {
        return Ok(Outcome::Skipped);
    };
    let parts = state.cleanup_parts();
    let Some(post) = repo::cleanup::trashed_post(&parts.db.read, id).await? else {
        return Ok(Outcome::Skipped);
    };
    // `purge` checks the trash again inside its transaction.
    match posts::purge_as(parts.db, &parts.pages_dir, &parts.media_dir, actor, id).await {
        Ok(()) => Ok(Outcome::Done {
            freed: u64::try_from(post.bytes).unwrap_or(0),
        }),
        Err(ServiceError::NotFound | ServiceError::Conflict(_)) => Ok(Outcome::Skipped),
        // The whole chain is kept (its causes, and a full disk for
        // `cleanup::failure_text`).
        Err(err) => Err(anyhow::Error::new(err).context(format!("cannot purge post {id}"))),
    }
}
