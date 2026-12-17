//! The images library: the stored images, newest first, with their use in
//! posts; upload, alt text and deletion of unused images.
//!
//! - An upload goes through [`media::check_image`] and
//!   [`media::store_file`] (metadata removed) under the app-wide heavy
//!   upload slot, then one transaction adds the row (or finds the row of
//!   the same bytes) and the audit entry; the media job is woken to make
//!   the variants.
//! - "In use" means a post references the image: from any revision, from
//!   a trashed post, or as its cover. Such an image cannot be deleted.
//!   Deleting removes the row first, then the original and its variants.

mod listing;
mod manage;
mod upload;

use std::path::PathBuf;

use tokio::sync::Notify;

use crate::db::Db;
use crate::services::media::ImageProblem;
use crate::services::staging;

pub use listing::{
    Filter, Kind, MediaRow, PER_PAGE, PostRef, USED_BY_MAX, Variant, get, list, summary, used_by,
    used_out_of_sight,
};
pub use manage::{ALT_MAX, delete, may_manage, set_alt};
pub use upload::{UploadFile, upload};

/// The parts of the state the library works on (built by
/// `AppState::library_parts`).
pub struct LibraryParts<'a> {
    pub db: &'a Db,
    pub media_dir: PathBuf,
    /// Wakes the media job after an upload stored a new image.
    pub media_jobs: &'a Notify,
}

/// Why a library change was refused.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("no such image")]
    NotFound,
    /// A post uses the image.
    #[error("image in use")]
    InUse,
    /// Longer than [`ALT_MAX`] characters.
    #[error("alt text too long")]
    AltTooLong,
    #[error("image refused: {0}")]
    Image(ImageProblem),
    /// The image work slot stayed busy (a large image is being processed):
    /// try again in a moment.
    #[error(transparent)]
    Busy(#[from] staging::ImageWorkBusy),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for LibraryError {
    fn from(err: sqlx::Error) -> Self {
        Self::Internal(err.into())
    }
}
