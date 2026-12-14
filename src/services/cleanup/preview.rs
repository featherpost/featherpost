//! The preview of a tool (the list the admin confirms) and the estimate
//! of what it would free.

use serde::Serialize;

use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::library::PostRef;
use crate::services::users::User;

use super::tool::Tool;
use super::{CleanupSource, PREVIEW_MAX};
use super::{largest, orphans, recompress, revisions, trash, unused, vacuum};

/// One line of a preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    /// What the confirm posts (an ID, a path, `db`).
    pub key: String,
    pub label: String,
    pub bytes: u64,
    /// Ticked when the page opens.
    pub ticked: bool,
    /// Has a tick box (false: listed only, or acted on as a whole).
    pub tickable: bool,
    /// The admin catalog key of a short note (the kind of item, why it is
    /// not tickable).
    pub note: Option<String>,
    /// The `{n}` of the note, when it has one (Old revisions: how many
    /// revisions or versions go).
    pub count: Option<u64>,
    /// The posts using it.
    pub used_by: Vec<PostRef>,
    /// A small image URL.
    pub thumb: Option<String>,
    /// When it happened (RFC 3339): a trashed post's time in the trash.
    pub when: Option<String>,
    /// What recompressing it makes of it (Recompress large originals).
    pub resize: Option<Resize>,
}

/// An image as "Recompress large originals" lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Resize {
    /// Its size as shown, in pixels.
    pub w: u32,
    pub h: u32,
    /// The width it gets; `None` when it keeps its size (only encoded
    /// again).
    pub to_w: Option<u32>,
    /// Its bytes now.
    pub size: u64,
    /// ≈ its bytes after (an estimate); `None` when it cannot be done.
    pub after: Option<u64>,
}

/// What a tool would do now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub tool: Tool,
    /// At most [`PREVIEW_MAX`], largest first.
    pub items: Vec<Item>,
    /// Candidates past [`PREVIEW_MAX`]: offered again after this run.
    pub more: u64,
    /// What the listed items take (or would free).
    pub total_bytes: u64,
    /// The admin catalog key of why the tool cannot run now.
    pub refused: Option<&'static str>,
    /// The current size of what the tool works on, when it has one
    /// (Compact the database: the database).
    pub current_bytes: Option<u64>,
}

impl Preview {
    /// Sort largest first, cap at [`PREVIEW_MAX`] and count the rest.
    pub fn new(tool: Tool, mut items: Vec<Item>) -> Self {
        items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.key.cmp(&b.key)));
        let more = items.len().saturating_sub(PREVIEW_MAX) as u64;
        items.truncate(PREVIEW_MAX);
        let total_bytes = items.iter().map(|i| i.bytes).sum();
        Self {
            tool,
            items,
            more,
            total_bytes,
            refused: None,
            current_bytes: None,
        }
    }
}

/// The preview of `tool`, as `actor`.
pub async fn preview(
    state: &impl CleanupSource,
    actor: &User,
    tool: Tool,
) -> Result<Preview, ServiceError> {
    access::require(actor, Perm::StorageManage)?;
    match tool {
        Tool::Largest => Ok(largest::preview(state).await?),
        Tool::UnusedImages => Ok(unused::preview(state).await?),
        Tool::Trash => Ok(trash::preview(state).await?),
        Tool::Revisions => Ok(revisions::preview(state).await?),
        Tool::Recompress => Ok(recompress::preview(state).await?),
        Tool::Orphans => Ok(orphans::preview(state).await?),
        Tool::Vacuum => Ok(vacuum::preview(state).await?),
    }
}

/// What `tool` would free now, counting every candidate (not only the
/// first [`PREVIEW_MAX`]); 0 for a view-only tool or one not built yet.
pub async fn estimate(
    state: &impl CleanupSource,
    tool: Tool,
) -> Result<u64, crate::services::ServiceError> {
    match tool {
        Tool::UnusedImages => unused::estimate(state).await,
        Tool::Trash => trash::estimate(state).await,
        Tool::Revisions => revisions::estimate(state).await,
        Tool::Recompress => recompress::estimate(state).await,
        Tool::Orphans => orphans::estimate(state).await,
        Tool::Vacuum => vacuum::estimate(state).await,
        _ => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str, bytes: u64) -> Item {
        Item {
            key: key.into(),
            label: key.into(),
            bytes,
            ticked: true,
            tickable: true,
            note: None,
            count: None,
            used_by: Vec::new(),
            thumb: None,
            when: None,
            resize: None,
        }
    }

    #[test]
    fn a_preview_is_largest_first_and_capped() {
        let items = (0..PREVIEW_MAX as u64 + 3)
            .map(|i| item(&i.to_string(), i))
            .collect();
        let p = Preview::new(Tool::Trash, items);
        assert_eq!(p.items.len(), PREVIEW_MAX);
        assert_eq!(p.more, 3);
        assert_eq!(p.items[0].bytes, PREVIEW_MAX as u64 + 2);
        assert!(p.items.windows(2).all(|w| w[0].bytes >= w[1].bytes));
    }
}
