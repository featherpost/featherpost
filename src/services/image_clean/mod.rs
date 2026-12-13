//! Metadata removal: a byte-level rewrite of an image file that drops the
//! blocks which can hold a location, a camera serial or editing history,
//! without decoding or re-encoding the picture.
//!
//! - **JPEG:** drops APP1 (Exif, XMP), APP13 (IPTC/Photoshop), APP2 other
//!   than `ICC_PROFILE` chunks, and COM. When the Exif block held an
//!   orientation from 2 to 8, a minimal Exif block with only that tag
//!   (0x0112) takes its place, so the picture still shows upright.
//! - **PNG:** drops `eXIf`, `tEXt`, `zTXt`, `iTXt` and `tIME` chunks.
//! - **WebP:** drops `EXIF` and `XMP ` chunks, clears their VP8X flags and
//!   writes the RIFF size again.
//! - **GIF:** drops comment extensions; application extensions (looping)
//!   stay.
//!
//! Everything else is copied byte for byte, the image data included.
//! Bytes after the image's end (JPEG EOI, PNG IEND, GIF trailer, RIFF
//! size) are dropped: phones append videos, second pictures and vendor
//! blocks there. A file whose structure is cut short or does not parse is
//! [`CleanError::Malformed`], a JPEG without EOI included; a PNG, GIF or
//! WebP that ends at a block boundary without its end marker is accepted.

mod exif;
mod gif;
mod jpeg;
mod png;
#[cfg(test)]
mod samples;
#[cfg(test)]
pub(crate) mod tests;
mod webp;

use crate::services::images::ImageFormat;

pub(crate) use exif::ifd0_entries;
pub(crate) use gif::{gif_colour_table, gif_sub_blocks_end};
pub(crate) use jpeg::jpeg_orientation;

#[cfg(test)]
pub(crate) use exif::orientation_segment;

use gif::clean_gif;
use jpeg::clean_jpeg;
use png::clean_png;
use webp::clean_webp;

/// Why a file cannot be cleaned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CleanError {
    /// The file's blocks cannot be read: cut short, a length past the end,
    /// or not the format it was sniffed as.
    #[error("malformed image")]
    Malformed,
}

/// The bytes of `bytes` (a `format` file) without its metadata blocks. An
/// ICO is returned unchanged.
pub(crate) fn clean(format: ImageFormat, bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
    match format {
        ImageFormat::Jpeg => clean_jpeg(bytes),
        ImageFormat::Png => clean_png(bytes),
        ImageFormat::Webp => clean_webp(bytes),
        ImageFormat::Gif => clean_gif(bytes),
        ImageFormat::Ico => Ok(bytes.to_vec()),
    }
}
