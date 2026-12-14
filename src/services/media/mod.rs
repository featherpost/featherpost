//! The media store: images cleaned of their metadata and kept under
//! `DATA_DIR/media/<aa>/<sha256>.<ext>` (the hash of the uploaded bytes),
//! one file and one `media` row per distinct content, and the posts that use them
//! (`post_media`).
//!
//! - The format comes from the magic number and must agree with the file
//!   name's extension; PNG, JPEG, GIF and WebP only (never SVG). Nothing is
//!   decoded or re-encoded; metadata blocks (Exif with GPS, XMP, IPTC,
//!   comments) are removed from the stored copy
//!   ([`image_clean`](crate::services::image_clean)), and the file is still
//!   named by the hash of the uploaded bytes.
//! - A file is written to `media/.tmp-<random>/` and linked into place; an
//!   existing file is never overwritten here. The media job
//!   (`jobs::media_variants`) adds WebP variants next to it
//!   (`aa/<sha256>-<w>.webp`) and cleans, in place, files stored before
//!   metadata removal existed.
//! - References are added on every save of a text post (create, save,
//!   autosave, restore) and only removed with the post: older revisions can
//!   be restored. Purging a post deletes the media no other post uses, and
//!   their files (original and variants) once the transaction has committed.

mod check;
mod files;
pub(crate) mod jobs;
mod refs;
mod store;

pub use crate::render::media_url::{
    VARIANT_WIDTHS, media_url, parse_media_url, valid_media_path, valid_served_path, variant_path,
};
pub use crate::services::images::ImageFormat;
pub use check::{Checked, IMAGE_MAX, ImageProblem, MAX_AREA, MAX_IMAGES, MAX_SIDE, check_image};
pub(crate) use files::{files_of, remove_unused_files};
pub(crate) use refs::{recompute_refs, release_for_purge, sync_refs};
pub(crate) use store::{Stored, is_turned, read_image_file, store_bytes, store_file, upsert};
