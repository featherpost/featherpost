//! Tool "Recompress large originals": JPEG, PNG and WebP still images
//! wider than [`MAX_WIDTH`] or larger than [`MIN_BYTES`], scaled down to
//! at most [`MAX_WIDTH`] px wide and encoded again in their own format
//! (JPEG quality 85 without metadata, PNG best compression, WebP lossy
//! quality 85; a JPEG or PNG keeps its ICC colour profile). The original
//! cannot be recovered.
//!
//! - **Preview.** The rows are picked from their columns (an image
//!   recompressed before, or not cleaned yet by the media job, is not
//!   offered), then each file's
//!   header is read (the first [`HEAD_BYTES`], the whole file when the
//!   header runs past them): an animated image is left out; one too large
//!   to decode under the decode budget, or a WebP with an ICC colour
//!   profile (the WebP encoder cannot keep it), is listed but cannot be
//!   ticked. The
//!   size shown comes from the header, not the row; a row that disagrees
//!   with its file (a run's row update lost to a restart or a failed
//!   commit) is corrected to it ([`sync_row`]), here and in the run.
//! - **Run, per image** ([`run_one`], in `recompress_run.rs`): the row
//!   and the file's header are checked again (an image that no longer
//!   qualifies, or cannot be decoded under the budget, is skipped), then,
//!   holding the image work slot (`staging`) as the media job does: read,
//!   decode, resize, encode
//!   on a blocking thread; a result not smaller than the file is dropped
//!   (skipped); otherwise it is written to `<name>.tmp-<random>` next to
//!   the original, synced, and renamed over it. The file is always the old
//!   one or the new one. A write failure (a full disk) removes the
//!   temporary file, leaves the original as it was and fails the item,
//!   which ends the run `failed`.
//! - Then, in one transaction: the row's `size_bytes`, `width`, `height`,
//!   `recompressed_at` and `clean = 1`, and a `media.recompress` audit
//!   entry with the bytes before and after. `sha256` and `path` stay (the
//!   hash is of the uploaded bytes, so uploading the original again finds
//!   this row); the variants are kept as they are.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::render::media_url::{media_url, variant_path};
use crate::repo;
use crate::repo::media::Recompressible;
use crate::services::images::ImageFormat;
use crate::services::library::{self, Variant};
use crate::services::media;
use crate::services::media::valid_media_path;
use crate::services::variants::{self, DecodeBudget, Shrink, Skip};

use super::{CleanupSource, Item, Preview, Resize, Tool};

pub use super::recompress_run::run_one;

/// The widest an image is kept, in pixels (as shown).
pub const MAX_WIDTH: u32 = 2560;

/// Images larger than this (2 MiB) are recompressed even when narrow.
pub const MIN_BYTES: u64 = 2 * 1024 * 1024;

/// How much of a file the preview reads for its header.
const HEAD_BYTES: u64 = 512 * 1024;

/// How many posts each item lists.
const USED_BY_MAX: i64 = 5;

/// The catalog key of an image too large to decode under the budget.
pub const TOO_LARGE_NOTE: &str = "storage.recompress_too_large";

/// The catalog key of a WebP with an ICC colour profile.
pub const ICC_NOTE: &str = "storage.recompress_note_icc";

/// From this many bytes per pixel a JPEG or WebP is taken to be saved at
/// a high quality (a camera, an export at 95), which quality 85 shrinks;
/// below it the file is already compressed and only the scaling helps.
const RICH_BYTES_PER_PIXEL: f64 = 0.3;

/// ≈ the bytes of a `mime` image `width` × `height` px (as shown) of
/// `size` bytes after recompressing: `size × r^1.5 × q`, where
/// `r = min(1, 2560 / width)` (a smaller image keeps more detail per
/// pixel, so its bytes fall slower than its area) and `q` is 0.8 for PNG,
/// 0.6 for a JPEG or WebP of at least 0.3 bytes per pixel, else 1. The run
/// reports the real number.
pub fn estimate_after(mime: &str, width: u64, height: u64, size: u64) -> u64 {
    let ratio = if width > u64::from(MAX_WIDTH) {
        f64::from(MAX_WIDTH) / width as f64
    } else {
        1.0
    };
    let pixels = (width * height) as f64;
    let factor = if mime == "image/png" {
        0.8
    } else if pixels > 0.0 && size as f64 / pixels >= RICH_BYTES_PER_PIXEL {
        0.6
    } else {
        1.0
    };
    (size as f64 * ratio.powf(1.5) * factor).round() as u64
}

/// The formats the tool works on.
pub(super) fn format_of(mime: &str) -> Option<ImageFormat> {
    match mime {
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/png" => Some(ImageFormat::Png),
        "image/webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

/// Whether an image of `shrink` (from its header) and `len` bytes is one
/// to recompress.
pub(super) fn qualifies(shrink: &Shrink, len: u64) -> bool {
    shrink.w > MAX_WIDTH || len > MIN_BYTES
}

/// What a file's header says.
enum Head {
    /// It can be recompressed: its sizes, and its bytes on disk.
    Fits(Shrink, u64),
    /// Too large to decode under the budget; its bytes on disk.
    TooLarge(u64),
    /// A WebP with an ICC colour profile; its bytes on disk.
    Profile(u64),
    /// Animated, missing or unreadable: not listed.
    Not,
}

/// Read the header of the `format` file at `file`. Blocking.
fn read_head(file: &Path, format: ImageFormat, budget: DecodeBudget) -> Head {
    let read = || -> std::io::Result<(Vec<u8>, u64)> {
        let input = std::fs::File::open(file)?;
        let len = input.metadata()?.len();
        let mut head = Vec::with_capacity(usize::try_from(len.min(HEAD_BYTES)).unwrap_or(0));
        input.take(HEAD_BYTES).read_to_end(&mut head)?;
        Ok((head, len))
    };
    let Ok((head, len)) = read() else {
        return Head::Not;
    };
    let mut checked = variants::decodable(format, &head, budget, MAX_WIDTH);
    if checked == Err(Skip::Decode) && (head.len() as u64) < len {
        // The header runs past the part read (large metadata): the whole
        // file, bounded by the upload limit.
        drop(head);
        checked = match media::read_image_file(file) {
            Ok(all) => variants::decodable(format, &all, budget, MAX_WIDTH),
            Err(_) => Err(Skip::Decode),
        };
    }
    match checked {
        Ok(shrink) => Head::Fits(shrink, len),
        Err(Skip::TooManyPixels) => Head::TooLarge(len),
        Err(Skip::ColourProfile) => Head::Profile(len),
        Err(_) => Head::Not,
    }
}

/// The smallest variant of a row, else its original.
fn thumb(row: &Recompressible) -> String {
    let variants: Vec<Variant> = row
        .variants
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default();
    variants.iter().min_by_key(|v| v.w).map_or_else(
        || media_url(&row.path),
        |v| media_url(&variant_path(&row.path, v.w)),
    )
}

/// Every image to recompress, by ≈ bytes saved (largest first), all
/// ticked; those too large to decode last, not tickable.
pub async fn preview(state: &impl CleanupSource) -> Result<Preview, crate::services::ServiceError> {
    let parts = state.cleanup_parts();
    let db = parts.db;
    let rows = repo::media::recompress_candidates(
        &db.read,
        i64::from(MAX_WIDTH),
        i64::try_from(MIN_BYTES).map_err(anyhow::Error::from)?,
    )
    .await?;
    let (rows, files): (Vec<Recompressible>, Vec<(PathBuf, ImageFormat)>) = rows
        .into_iter()
        .filter(|row| valid_media_path(&row.path))
        .filter_map(|row| {
            let format = format_of(&row.mime)?;
            let file = parts.media_dir.join(&row.path);
            Some((row, (file, format)))
        })
        .unzip();
    let budget = parts.decode_budget;
    let heads = tokio::task::spawn_blocking(move || {
        files
            .iter()
            .map(|(file, format)| read_head(file, *format, budget))
            .collect::<Vec<_>>()
    })
    .await
    .context("reading the image headers stopped")?;

    let mut items = Vec::new();
    let mut corrected = false;
    for (row, head) in rows.into_iter().zip(heads) {
        if let Head::Fits(shrink, len) = &head {
            corrected |= sync_row(db, &row, shrink, *len).await?;
        }
        let (resize, bytes, note) = match head {
            Head::Fits(shrink, len) if qualifies(&shrink, len) => {
                let after =
                    estimate_after(&row.mime, u64::from(shrink.w), u64::from(shrink.h), len);
                let resize = Resize {
                    w: shrink.w,
                    h: shrink.h,
                    to_w: shrink.resized().then_some(shrink.to_w),
                    size: len,
                    after: Some(after),
                };
                (resize, len.saturating_sub(after), None)
            }
            Head::TooLarge(len) | Head::Profile(len) => {
                let side = |v: i64| u32::try_from(v).unwrap_or(0);
                let resize = Resize {
                    w: side(row.width),
                    h: side(row.height),
                    to_w: None,
                    size: len,
                    after: None,
                };
                let note = if matches!(head, Head::Profile(_)) {
                    ICC_NOTE
                } else {
                    TOO_LARGE_NOTE
                };
                (resize, 0, Some(note.to_string()))
            }
            Head::Fits(..) | Head::Not => continue,
        };
        let (used_by, _) = library::used_by(db, None, row.id, USED_BY_MAX).await?;
        items.push(Item {
            key: row.id.to_string(),
            thumb: Some(thumb(&row)),
            label: row.original_name,
            bytes,
            ticked: note.is_none(),
            tickable: note.is_none(),
            note,
            count: None,
            used_by,
            when: None,
            resize: Some(resize),
        });
    }
    if corrected {
        // Pages write `width`/`height` from the rows.
        parts.pages.clear_pages();
    }
    Ok(Preview::new(Tool::Recompress, items))
}

/// Correct `row` to its file (`shrink`: its size as shown from the
/// header; `len` bytes) when they disagree. A run whose row update was
/// lost (a restart or a failed commit after the rename) leaves the new
/// file with the old row; the row is set to what the file is, and marked
/// recompressed when the file no longer qualifies, so it is neither listed
/// nor estimated again. Returns whether the row changed.
pub(super) async fn sync_row(
    db: &crate::db::Db,
    row: &Recompressible,
    shrink: &Shrink,
    len: u64,
) -> anyhow::Result<bool> {
    let n = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    let seen = (i64::from(shrink.w), i64::from(shrink.h), n(len));
    if (row.width, row.height, row.size_bytes) == seen {
        return Ok(false);
    }
    let at = (!qualifies(shrink, len)).then(|| crate::db::timestamp(jiff::Timestamp::now()));
    tracing::info!(
        media = row.id,
        width = shrink.w,
        height = shrink.h,
        bytes = len,
        "recompress: the row is corrected to its file"
    );
    repo::media::sync_to_file(
        &db.write,
        row.id,
        &row.path,
        (seen.0, seen.1),
        seen.2,
        at.as_deref(),
    )
    .await
}

/// ≈ what recompressing every candidate frees, from the rows' columns
/// alone (`mime`, `width`, `height`, `size_bytes`). The Storage page asks for it on
/// every load, so no file is read: animated images and those too large to
/// decode, which the preview finds from each file's header, are counted
/// here too.
pub async fn estimate(state: &impl CleanupSource) -> Result<u64, crate::services::ServiceError> {
    let db = state.cleanup_parts().db;
    let rows = repo::media::recompress_candidates(
        &db.read,
        i64::from(MAX_WIDTH),
        i64::try_from(MIN_BYTES).map_err(anyhow::Error::from)?,
    )
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let size = u64::try_from(row.size_bytes).unwrap_or(0);
            let width = u64::try_from(row.width).unwrap_or(0);
            let height = u64::try_from(row.height).unwrap_or(0);
            size.saturating_sub(estimate_after(&row.mime, width, height, size))
        })
        .sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_estimate_scales_by_width_and_format() {
        // 5120 × 2560 at 0.5 bytes per pixel: (1/2)^1.5, then × 0.6.
        let rich = 6_553_600;
        assert_eq!(estimate_after("image/jpeg", 5120, 2560, rich), 1_390_229);
        assert_eq!(estimate_after("image/webp", 5120, 2560, rich), 1_390_229);
        assert_eq!(estimate_after("image/png", 5120, 2560, rich), 1_853_638);
        // Narrower than 2560: only the format factor.
        assert_eq!(estimate_after("image/png", 1200, 800, 3_000_000), 2_400_000);
        assert_eq!(
            estimate_after("image/jpeg", 2560, 1700, 3_000_000),
            1_800_000
        );
    }

    #[test]
    fn an_already_compressed_jpeg_only_shrinks_by_its_size() {
        // 3600 × 2400 in 305 kB (0.035 bytes per pixel): no quality
        // factor. A real run freed 96 kB; the old × 0.6 said 213 kB.
        let after = estimate_after("image/jpeg", 3600, 2400, 305_285);
        assert_eq!(after, 183_068);
        assert_eq!(estimate_after("image/jpeg", 2000, 1000, 100_000), 100_000);
    }

    #[test]
    fn an_image_qualifies_by_width_or_bytes() {
        let shrink = |w| Shrink {
            w,
            h: 100,
            to_w: w.min(MAX_WIDTH),
            to_h: 100,
        };
        assert!(qualifies(&shrink(2561), 10));
        assert!(!qualifies(&shrink(2560), MIN_BYTES));
        assert!(qualifies(&shrink(2560), MIN_BYTES + 1));
    }
}
