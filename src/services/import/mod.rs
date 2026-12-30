//! Importing a Markdown or HTML upload as a draft, or as the content of
//! the About page or the portfolio ([`Target`]), in three steps: the
//! upload is kept in a session folder (`DATA_DIR/tmp/import-<id>/`) and
//! analysed into a report; the admin may change the entry file or add
//! missing images; confirm creates the draft (a text post with its images
//! in the media store, or an HTML post through `html_posts`).
//!
//! - Nothing in an upload is ever fetched: remote images stay remote.
//! - Markdown goes through `render::markdown` (and later `render::doc` and
//!   ammonia); images are stored (metadata removed) only at confirm.
//! - A session belongs to its creator: anyone else, an unknown, malformed
//!   or expired id is `NotFound`. Sessions live 24 hours; a user keeps at
//!   most [`MAX_OPEN_SESSIONS`].
//! - Work that unpacks or stores runs on a blocking thread that owns the
//!   heavy upload slot (`staging::upload_permit`) until it ends. Each
//!   image is stored under the image work slot, taken per image, so the
//!   media job gets a turn between the images of a long import.

pub mod html_refs;

mod analyse;
mod confirm;
mod content;
mod entry;
mod images;
mod lifecycle;
mod report;
mod resolve;
mod review;
mod session;
mod testing;
mod upload;

use std::path::PathBuf;
use std::sync::Arc;

use crate::db::Db;
use crate::services::html_posts::HtmlParts;
use crate::services::{ClearPages, ServiceError};

pub use confirm::confirm;
pub use lifecycle::{cancel, open_sessions, sweep};
pub use report::{
    Counts, Created, FrontMatterReport, HtmlReport, ImageRow, Kind, Outcome, PageChange, Report,
    ReportState, SessionSummary, Target, Truncated,
};
pub use review::{add_files, added_upload_path, report, set_entry};
pub use upload::{SessionDir, UploadFile, new_session, start};

pub use crate::render::front_matter::FRONT_MATTER_MAX;
pub use crate::render::markdown::{MAX_BLOCK_DEPTH, MD_FILE_MAX};
pub use crate::services::media::MAX_IMAGES;

/// Largest upload, in bytes (100 MiB).
pub const IMPORT_UPLOAD_MAX: u64 = 100 * 1024 * 1024;
/// Most unfinished sessions per user: a new upload deletes the oldest.
pub const MAX_OPEN_SESSIONS: usize = 3;
/// How long a session lives.
pub const SESSION_TTL: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);
/// Most rows of each report list; the rest are counted in `truncated`.
pub const LIST_MAX: usize = 500;
/// Most lines and bytes kept of the files the browser skipped.
pub const SKIPPED_FIELD_MAX_LINES: usize = 2000;
pub const SKIPPED_FIELD_MAX_BYTES: usize = 64 * 1024;
/// Upload types accepted (lower-case extension).
pub const ACCEPTED_EXTENSIONS: &[&str] = &["md", "markdown", "html", "htm", "zip"];
/// Files kept from a Markdown bundle; others are skipped and listed.
pub const MARKDOWN_BUNDLE_EXTENSIONS: &[&str] =
    &["md", "markdown", "png", "jpg", "jpeg", "gif", "webp"];
/// Types accepted when adding missing images.
pub const ADD_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "zip"];

/// Every catalog key the service can hand to the screens: refusals,
/// report warnings, image outcomes and the missing image box.
pub const MESSAGE_KEYS: &[&str] = &[
    "error.import_type",
    "error.import_too_large",
    "error.import_md_too_large",
    "error.import_no_entry",
    "error.import_portfolio_md",
    "error.import_portfolio_no_entry",
    "error.import_too_long",
    "error.import_too_many_images",
    "error.import_entry",
    "error.import_add_type",
    "import.html_not_allowed",
    "import.missing_placeholder",
    "import.warn_several_entries",
    "import.warn_invalid_utf8",
    "import.warn_title_cut",
    "import.warn_tag_cut",
    "import.warn_date_future",
    "import.warn_date_invalid",
    "import.warn_slug_invalid",
    "import.warn_slug_taken",
    "import.front_unterminated",
    "import.front_too_large",
    "import.front_malformed",
    "import.front_summary_cut",
    "import.front_tags_cut",
    "import.result_stored",
    "import.result_case",
    "import.result_missing",
    "import.result_external",
    "import.result_unsupported_type",
    "import.result_invalid",
    "import.result_too_large",
    "import.result_unsupported_source",
];

/// The parts of the application state the import service works on (see
/// `AppState::import_parts`).
pub struct ImportParts<'a> {
    pub db: &'a Db,
    /// `DATA_DIR/tmp`.
    pub tmp_dir: PathBuf,
    /// `DATA_DIR/media`.
    pub media_dir: PathBuf,
    /// `DATA_DIR/pages`.
    pub pages_dir: PathBuf,
    /// Owned, so a confirm can clear the cache from its own task.
    pub pages: Arc<dyn ClearPages>,
    /// The site's time zone, for front matter dates without an offset.
    pub site_tz: jiff::tz::TimeZone,
}

impl ImportParts<'_> {
    /// The parts the HTML post services need.
    pub fn html(&self) -> HtmlParts<'_> {
        HtmlParts {
            db: self.db,
            pages_dir: self.pages_dir.clone(),
            pages: self.pages.as_ref(),
        }
    }
}

/// A refusal with its catalog key.
fn refused(key: &'static str) -> ServiceError {
    ServiceError::Refused { key, detail: None }
}

fn internal(err: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(anyhow::anyhow!("{err}"))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ServiceError> {
    tokio::task::spawn_blocking(f).await.map_err(internal)
}
