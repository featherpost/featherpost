//! Static HTML posts: an uploaded `.html` file or `.zip` bundle shown as a
//! post. Each upload is an immutable version stored in
//! `DATA_DIR/pages/<post_id>/v<n>/`; the post names its live version. The
//! rest of the life cycle (publish, schedule, trash, restore, purge, tags,
//! slug) is the one of `services::posts`.

mod bundle;
mod edit;
mod special;
mod text;
mod upload;
mod versions;

use std::path::{Path, PathBuf};

use crate::db::Db;
use crate::services::{ClearPages, ServiceError};
use fp_theme::archive::Limits;

pub use bundle::{Bundle, unpack, unpack_file};
pub use edit::{HtmlMeta, HtmlPost, get, save_meta};
pub(crate) use special::put_page;
pub use text::{PageText, excerpt, page_text};
pub use upload::{add_version, add_version_from_path, create, create_from_path};
pub use versions::{
    DisplayMode, HtmlVersion, HtmlView, PublicVersion, find_version, public_version, rollback,
    set_display_mode, versions,
};
pub(crate) use versions::{remove_files, remove_version_files};

/// Largest `.zip` upload, in bytes (100 MiB).
pub const HTML_ZIP_MAX: usize = 100 * 1024 * 1024;

/// Largest single `.html` / `.htm` upload, in bytes (10 MiB).
pub const HTML_FILE_MAX: usize = 10 * 1024 * 1024;

/// Caps on what a bundle zip may unpack to.
pub const HTML_ZIP_LIMITS: Limits = Limits {
    max_entries: 2000,
    max_total_bytes: 200 * 1024 * 1024,
    max_ratio: 100,
};

/// File extensions stored from a bundle (compared in lower case). Other
/// files are skipped and listed back to the admin.
pub const ALLOWED_EXTENSIONS: &[&str] = &[
    "html", "htm", "css", "js", "mjs", "json", "map", "txt", "xml", "csv", "svg", "png", "jpg",
    "jpeg", "gif", "webp", "avif", "ico", "bmp", "woff", "woff2", "ttf", "otf", "eot", "wasm",
    "mp3", "wav", "ogg",
];

/// Most characters of a version's stored excerpt.
pub const EXCERPT_CHARS: usize = 300;

/// The parts of the application state the HTML post services work on (see
/// `AppState::html_parts`).
pub struct HtmlParts<'a> {
    pub db: &'a Db,
    /// `DATA_DIR/pages`.
    pub pages_dir: PathBuf,
    pub pages: &'a dyn ClearPages,
}

/// The folder of version `version` of post `post_id`.
pub fn version_dir(pages_dir: &Path, post_id: i64, version: i64) -> PathBuf {
    post_dir(pages_dir, post_id).join(format!("v{version}"))
}

/// The folder holding every version of post `post_id`.
pub(crate) fn post_dir(pages_dir: &Path, post_id: i64) -> PathBuf {
    pages_dir.join(post_id.to_string())
}

fn refused(key: &'static str) -> ServiceError {
    ServiceError::Refused { key, detail: None }
}

fn internal(err: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(anyhow::anyhow!("{err}"))
}
