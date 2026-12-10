//! The verdict of a theme upload: [`check_zip`] runs every check the admin
//! runs on an uploaded theme zip, in the same order, and writes nothing.
//! The server's upload, `featherpost theme check` and the theme kit all
//! call it, so they cannot disagree.

use bytes::Bytes;
use sha2::{Digest, Sha256};

use crate::archive::{self, ArchiveError, Limits};
use crate::theme::{Theme, ThemeLoadError, ThemeSource};

/// Largest theme zip accepted, in bytes (20 MiB).
pub const THEME_ZIP_MAX: usize = 20 * 1024 * 1024;

/// Caps on what a theme zip may unpack to.
pub const THEME_ZIP_LIMITS: Limits = Limits {
    max_entries: 500,
    max_total_bytes: 50 * 1024 * 1024,
    max_ratio: 100,
};

/// A theme zip that passed every check of an upload, before anything is
/// written.
#[derive(Debug)]
pub struct CheckedZip {
    /// The loaded theme.
    pub theme: Theme,
    /// Its files, by path inside the theme.
    pub files: Vec<(String, Bytes)>,
    /// SHA-256 of the zip, lowercase hex.
    pub sha256: String,
}

/// Why a theme zip would be refused.
#[derive(Debug, thiserror::Error)]
pub enum ZipCheckError {
    /// Larger than [`THEME_ZIP_MAX`].
    #[error("theme zip larger than 20 MiB")]
    TooLarge,
    /// Not a zip, or unsafe or too large once unpacked.
    #[error(transparent)]
    Archive(ArchiveError),
    /// The theme fails a check (layout, manifest, templates, samples).
    #[error(transparent)]
    Theme(ThemeLoadError),
}

impl ZipCheckError {
    /// Stable code of the refusal: `theme_too_large`, the archive's code
    /// (`zip_not_zip`, …) or `theme_invalid`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooLarge => "theme_too_large",
            Self::Archive(err) => err.code(),
            Self::Theme(_) => "theme_invalid",
        }
    }
}

/// Check a theme zip exactly as an upload is checked: its size, safe
/// paths and unpacked limits, the theme loads, and every template renders
/// with the samples. Nothing is written. The first problem found is the
/// error.
pub fn check_zip(zip: &[u8]) -> Result<CheckedZip, ZipCheckError> {
    if zip.len() > THEME_ZIP_MAX {
        return Err(ZipCheckError::TooLarge);
    }
    let entries = archive::read_zip(zip, &THEME_ZIP_LIMITS).map_err(ZipCheckError::Archive)?;
    let files: Vec<(String, Bytes)> = entries.into_iter().map(|e| (e.path, e.bytes)).collect();
    let theme =
        Theme::from_entries(files.clone(), ThemeSource::Uploaded).map_err(ZipCheckError::Theme)?;
    theme.check_samples().map_err(ZipCheckError::Theme)?;
    let sha256 = Sha256::digest(zip)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(CheckedZip {
        theme,
        files,
        sha256,
    })
}
