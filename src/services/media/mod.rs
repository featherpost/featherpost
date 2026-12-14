//! The media store: images cleaned of their metadata and kept under
//! `DATA_DIR/media/<aa>/<sha256>.<ext>` (the hash of the uploaded bytes),
//! one file and one `media` row per distinct content, and the posts that use them
//! (`post_media`).
//!
//! - The format comes from the magic number and must agree with the file
//!   name's extension; PNG, JPEG, GIF and WebP only (never SVG). Nothing is
//!   decoded or re-encoded; metadata blocks (Exif with GPS, XMP, IPTC,
//!   comments) are removed from the stored copy ([`image_clean`]), and the
//!   file is still named by the hash of the uploaded bytes.
//! - A file is written to `media/.tmp-<random>/` and linked into place; an
//!   existing file is never overwritten here. The media job
//!   (`jobs::media_variants`) adds WebP variants next to it
//!   (`aa/<sha256>-<w>.webp`) and cleans, in place, files stored before
//!   metadata removal existed.
//! - References are added on every save of a text post (create, save,
//!   autosave, restore) and only removed with the post: older revisions can
//!   be restored. Purging a post deletes the media no other post uses, and
//!   their files (original and variants) once the transaction has committed.

use std::io::{Read, Write};
use std::path::Path;

use anyhow::Context;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;

use crate::repo;
use crate::services::image_clean;
use crate::services::images::{self, file_name};
use crate::services::staging;
use crate::services::users::User;

pub use crate::render::media_url::{
    VARIANT_WIDTHS, media_url, parse_media_url, valid_media_path, valid_served_path, variant_path,
};
pub use crate::services::images::ImageFormat;

/// Largest image, in bytes (20 MiB).
pub const IMAGE_MAX: u64 = 20 * 1024 * 1024;
/// Longest side, in pixels.
pub const MAX_SIDE: u32 = 16_384;
/// Most pixels (width × height).
pub const MAX_AREA: u64 = 100_000_000;
/// Most distinct images one import may store.
pub const MAX_IMAGES: usize = 500;

/// What [`check_image`] found in an accepted image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checked {
    /// PNG, JPEG, GIF or WebP; decides the stored extension.
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
}

/// Why an image is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ImageProblem {
    /// Not a PNG, JPEG, GIF or WebP name (SVG, AVIF, HEIC, BMP, TIFF, ICO…).
    #[error("unsupported image type")]
    UnsupportedType,
    /// The bytes are not the image the name says, the header cannot be
    /// read, or the dimensions are over the caps.
    #[error("invalid image")]
    Invalid,
    /// Over [`IMAGE_MAX`].
    #[error("image too large")]
    TooLarge,
}

impl ImageProblem {
    /// Stable code for reports: `unsupported_type`, `invalid`, `too_large`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnsupportedType => "unsupported_type",
            Self::Invalid => "invalid",
            Self::TooLarge => "too_large",
        }
    }
}

/// The format a file name's extension promises (any case), when it is
/// one the store accepts.
fn format_of_name(name: &str) -> Option<ImageFormat> {
    let (_, ext) = name.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

/// Check an image by its name, the start of its bytes and its full size.
/// `bytes_head` must hold the header (the whole file is always enough; a
/// JPEG's size can sit after large metadata blocks). Checks in order: the
/// name's extension (`UnsupportedType`), the size (`TooLarge`), then the
/// magic number against the extension and the dimensions (`Invalid`).
pub fn check_image(name: &str, bytes_head: &[u8], size: u64) -> Result<Checked, ImageProblem> {
    let promised = format_of_name(name).ok_or(ImageProblem::UnsupportedType)?;
    if size > IMAGE_MAX {
        return Err(ImageProblem::TooLarge);
    }
    if images::sniff(bytes_head) != Some(promised) {
        return Err(ImageProblem::Invalid);
    }
    let (width, height) = images::dimensions(bytes_head).ok_or(ImageProblem::Invalid)?;
    let fits = |side: u32| (1..=MAX_SIDE).contains(&side);
    if !fits(width) || !fits(height) || u64::from(width) * u64::from(height) > MAX_AREA {
        return Err(ImageProblem::Invalid);
    }
    Ok(Checked {
        format: promised,
        width,
        height,
    })
}

/// A file in the media store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stored {
    /// SHA-256 of the uploaded bytes, lowercase hex.
    pub sha256: String,
    /// `aa/<sha256>.<ext>` below the media folder.
    pub path: String,
    /// Size in bytes of the stored (cleaned) file.
    pub size: u64,
    /// `false` when the same bytes were already stored (nothing written).
    pub created_file: bool,
    /// A JPEG shown turned a quarter (Exif orientation 5 to 8): its
    /// displayed width is its stored height.
    pub turned: bool,
}

/// Copy `source` into the media store as a `format` file, hashing while
/// copying: to `media/.tmp-<random>/` first, cleaned of its metadata
/// there, then linked to its final path unless a file is already there
/// (then the copy is dropped). An existing file is never overwritten. A
/// file whose blocks cannot be parsed is refused (`cannot clean`).
/// Blocking: call it on a blocking thread. A caller that fails after this
/// may remove the file only when `created_file` is true.
pub(crate) fn store_file(
    media_dir: &Path,
    source: &Path,
    format: ImageFormat,
) -> anyhow::Result<Stored> {
    let uploaded = read_image_file(source)?;
    store_bytes(media_dir, uploaded, format)
        .with_context(|| format!("cannot store {}", source.display()))
}

/// [`store_file`] for bytes already read (with [`read_image_file`]): they
/// are dropped as soon as their cleaned copy exists, so at most the two
/// are held at once. Blocking.
pub(crate) fn store_bytes(
    media_dir: &Path,
    uploaded: Vec<u8>,
    format: ImageFormat,
) -> anyhow::Result<Stored> {
    let tmp = staging::temp_dir_in(media_dir);
    std::fs::create_dir_all(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
    let result = copy_into_place(media_dir, &tmp, uploaded, format);
    staging::remove_dir(&tmp);
    result
}

/// The bytes of an image file, at most [`IMAGE_MAX`], in one buffer sized
/// from the file's length (no doubling while it grows). Blocking.
pub(crate) fn read_image_file(source: &Path) -> anyhow::Result<Vec<u8>> {
    let input =
        std::fs::File::open(source).with_context(|| format!("cannot open {}", source.display()))?;
    let len = input
        .metadata()
        .with_context(|| format!("cannot read {}", source.display()))?
        .len();
    anyhow::ensure!(
        len <= IMAGE_MAX,
        "{} is over the image limit",
        source.display()
    );
    let mut bytes = Vec::with_capacity(usize::try_from(len)?);
    // One byte past the limit tells a file that grew since from one that
    // is exactly at it.
    input
        .take(IMAGE_MAX + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", source.display()))?;
    anyhow::ensure!(
        bytes.len() as u64 <= IMAGE_MAX,
        "{} grew past the image limit",
        source.display()
    );
    Ok(bytes)
}

fn copy_into_place(
    media_dir: &Path,
    tmp: &Path,
    uploaded: Vec<u8>,
    format: ImageFormat,
) -> anyhow::Result<Stored> {
    let staged = tmp.join("file");
    // The hash of the uploaded bytes names the file, which holds them
    // without their metadata.
    let sha256: String = Sha256::digest(&uploaded)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let cleaned = image_clean::clean(format, &uploaded).context("cannot clean the image")?;
    drop(uploaded);
    let turned = is_turned(format, &cleaned);
    let mut output = std::fs::File::create(&staged)
        .with_context(|| format!("cannot create {}", staged.display()))?;
    output
        .write_all(&cleaned)
        .and_then(|()| output.sync_all())
        .with_context(|| format!("cannot write {}", staged.display()))?;
    drop(output);
    let size = cleaned.len() as u64;
    drop(cleaned);
    let path = format!("{}/{sha256}.{}", &sha256[..2], format.ext());
    let target = media_dir.join(&path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    // A hard link fails when the target exists, so two stores of the same
    // bytes at once cannot overwrite each other.
    let created_file = match std::fs::hard_link(&staged, &target) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => false,
        // A file system without hard links: check, then rename.
        Err(_) if target.exists() => false,
        Err(_) => {
            std::fs::rename(&staged, &target)
                .with_context(|| format!("cannot move a file to {}", target.display()))?;
            true
        }
    };
    Ok(Stored {
        sha256,
        path,
        size,
        created_file,
        turned,
    })
}

/// Whether a `format` file is shown turned a quarter: a JPEG with Exif
/// orientation 5 to 8.
pub(crate) fn is_turned(format: ImageFormat, bytes: &[u8]) -> bool {
    format == ImageFormat::Jpeg
        && image_clean::jpeg_orientation(bytes).is_some_and(|o| (5..=8).contains(&o))
}

/// Insert the media row of a stored file, or find the row of the same
/// bytes (which is kept as it is); returns its ID. The row holds the
/// displayed size (swapped for a turned JPEG) and is marked clean.
pub(crate) async fn upsert(
    tx: &mut SqliteConnection,
    stored: &Stored,
    checked: &Checked,
    original_name: &str,
    actor: &User,
) -> anyhow::Result<i64> {
    let name = file_name(original_name);
    let (width, height) = if stored.turned {
        (checked.height, checked.width)
    } else {
        (checked.width, checked.height)
    };
    repo::media::insert_or_get(
        tx,
        &repo::media::NewMedia {
            sha256: &stored.sha256,
            path: &stored.path,
            mime: checked.format.content_type(),
            size_bytes: i64::try_from(stored.size).context("image size")?,
            width: i64::from(width),
            height: i64::from(height),
            original_name: &name,
            uploaded_by: Some(actor.id),
            clean: true,
        },
    )
    .await
}

/// The media job's view of the `media` table (`jobs::media_variants`).
pub(crate) mod jobs {
    use crate::db::Db;
    use crate::repo::media as repo;

    pub(crate) use crate::repo::media::PendingMedia;

    /// The next row with work left, oldest first (see `repo::media::next_pending`).
    pub(crate) async fn next_pending(db: &Db) -> anyhow::Result<Option<PendingMedia>> {
        repo::next_pending(&db.read).await
    }

    /// Close the rows out of attempts (`[]`, `failed` or `clean`).
    pub(crate) async fn finish_exhausted(db: &Db) -> anyhow::Result<u64> {
        repo::finish_exhausted(&db.write).await
    }

    /// Count an attempt on media `id`, before the work starts.
    pub(crate) async fn bump_attempt(db: &Db, id: i64) -> anyhow::Result<()> {
        repo::bump_attempt(&db.write, id).await
    }

    /// Store the variants JSON of media `id`, or `[]` and why; `false`
    /// when the row is gone.
    pub(crate) async fn set_variants(
        db: &Db,
        id: i64,
        json: &str,
        error: Option<&str>,
    ) -> anyhow::Result<bool> {
        repo::set_variants(&db.write, id, json, error).await
    }

    /// The file of media `id` was missing (see `repo::media::mark_missing`).
    pub(crate) async fn mark_missing(db: &Db, id: i64) -> anyhow::Result<()> {
        repo::mark_missing(&db.write, id).await
    }

    /// Store the displayed size of media `id`; `false` when the row is gone.
    pub(crate) async fn set_size(
        db: &Db,
        id: i64,
        (width, height): (u32, u32),
    ) -> anyhow::Result<bool> {
        repo::set_size(&db.write, id, width.into(), height.into()).await
    }

    /// Mark media `id` clean with its displayed size and file size;
    /// `false` when the row is gone.
    pub(crate) async fn set_clean(
        db: &Db,
        id: i64,
        (width, height): (u32, u32),
        size_bytes: u64,
    ) -> anyhow::Result<bool> {
        let size = i64::try_from(size_bytes)?;
        repo::set_clean(&db.write, id, width.into(), height.into(), size).await
    }
}

/// The stored paths of the media URLs in a TipTap document: image `src`
/// and link `href` values that are exactly a media URL, without
/// duplicates, in order of first use. Invalid JSON has none.
pub(crate) fn media_paths(content_json: &str) -> Vec<String> {
    fn walk(node: &Value, out: &mut Vec<String>) {
        let attr = |v: &Value, name: &str| -> Option<String> {
            let value = v.get("attrs")?.get(name)?.as_str()?.trim();
            parse_media_url(value).map(str::to_string)
        };
        if node.get("type").and_then(Value::as_str) == Some("image") {
            out.extend(attr(node, "src"));
        }
        for mark in node
            .get("marks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if mark.get("type").and_then(Value::as_str) == Some("link") {
                out.extend(attr(mark, "href"));
            }
        }
        for child in node
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            walk(child, out);
        }
    }
    let Ok(root) = serde_json::from_str::<Value>(content_json) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    walk(&root, &mut found);
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert(p.clone()));
    found
}

/// Record the media `content_json` uses for post `post_id` (stored media
/// only; unknown paths are ignored). References are never removed here.
pub(crate) async fn sync_refs(
    tx: &mut SqliteConnection,
    post_id: i64,
    content_json: &str,
) -> anyhow::Result<()> {
    let paths = media_paths(content_json);
    if paths.is_empty() {
        return Ok(());
    }
    repo::media::add_refs(tx, post_id, &paths).await
}

/// Record again, from scratch, the media post `post_id` uses: the images
/// and links of every revision it still has (the autosave included) plus
/// its cover. References only older revisions or a former cover held go;
/// the images themselves stay (the "Unused images" tool offers them).
pub(crate) async fn recompute_refs(tx: &mut SqliteConnection, post_id: i64) -> anyhow::Result<()> {
    repo::media::clear_refs(tx, post_id).await?;
    let mut paths = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for content in repo::revisions::contents(tx, post_id).await? {
        for path in media_paths(&content) {
            if seen.insert(path.clone()) {
                paths.push(path);
            }
        }
    }
    repo::media::add_refs(tx, post_id, &paths).await?;
    if let Some(cover) = repo::posts::find(&mut *tx, post_id)
        .await?
        .and_then(|post| post.cover_media_id)
    {
        repo::media::add_ref(&mut *tx, post_id, cover).await?;
    }
    Ok(())
}

/// Inside a purge, before the post row is deleted: drop the post's
/// references and delete the media rows no other post uses. Returns their
/// paths; remove the files with [`remove_files`] after the commit.
pub(crate) async fn release_for_purge(
    tx: &mut SqliteConnection,
    post_id: i64,
) -> anyhow::Result<Vec<String>> {
    repo::media::release_post(tx, post_id).await
}

/// [`remove_files`] for the paths that have no media row (checked now,
/// after the caller's commit): an import may have stored the same bytes
/// again in the meantime, and its row needs the file. A failed check
/// keeps the file.
///
/// The check and the unlink both happen while this holds the only write
/// connection, so no transaction can commit a row for one of the paths in
/// between: an import either commits first (the file is kept) or starts
/// after the unlink (its confirm finds the file gone and copies it again).
/// Call it only after the caller's own transaction has ended.
pub(crate) async fn remove_unused_files(db: &crate::db::Db, media_dir: &Path, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let mut conn = match db.write.acquire().await {
        Ok(conn) => conn,
        Err(err) => {
            tracing::warn!(error = %err, "keeping media files: cannot check them");
            return;
        }
    };
    let mut unused = Vec::with_capacity(paths.len());
    for path in paths {
        match repo::media::path_in_use(&mut *conn, &path).await {
            Ok(false) => unused.push(path),
            Ok(true) => tracing::info!(path, "keeping a media file used again"),
            Err(err) => tracing::warn!(path, error = %err, "keeping a media file: cannot check it"),
        }
    }
    remove_files(media_dir, unused).await;
    drop(conn);
}

/// The files of the stored file `path`: itself, then every variant it
/// may have (smallest first). None for a path of another form.
pub(crate) fn files_of(path: &str) -> Vec<String> {
    if !valid_media_path(path) {
        return Vec::new();
    }
    let mut files = vec![path.to_string()];
    files.extend(VARIANT_WIDTHS.iter().map(|&w| variant_path(path, w)));
    files
}

/// Remove the files of the stored files at `paths` (below `media_dir`):
/// each original and its variants ([`files_of`]). A missing file is fine;
/// any other failure is logged, never returned: the rows are already gone.
pub(crate) async fn remove_files(media_dir: &Path, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let media_dir = media_dir.to_path_buf();
    let removed = tokio::task::spawn_blocking(move || {
        for path in paths {
            let files = files_of(&path);
            if files.is_empty() {
                tracing::warn!(path, "not removing a media file with an unexpected path");
                continue;
            }
            for name in files {
                remove_one(&media_dir.join(name));
            }
        }
    })
    .await;
    if let Err(err) = removed {
        tracing::warn!(error = %err, "cannot remove media files");
    }
}

/// Remove `file`; a missing file is fine, any other failure is logged.
fn remove_one(file: &Path) {
    if let Err(err) = std::fs::remove_file(file)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(file = %file.display(), error = %err, "cannot remove a media file");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::images::fixtures::*;

    #[test]
    fn accepts_png_jpeg_gif_webp_with_dimensions() {
        let ok = |name: &str, bytes: &[u8]| {
            check_image(name, bytes, bytes.len() as u64).map(|c| (c.format, c.width, c.height))
        };
        assert_eq!(ok("a.png", &png(30, 20)), Ok((ImageFormat::Png, 30, 20)));
        assert_eq!(ok("a.jpg", &jpeg(30, 20)), Ok((ImageFormat::Jpeg, 30, 20)));
        assert_eq!(
            ok("dir/A.JPEG", &jpeg(30, 20)),
            Ok((ImageFormat::Jpeg, 30, 20))
        );
        assert_eq!(ok("a.gif", &gif(30, 20)), Ok((ImageFormat::Gif, 30, 20)));
        assert_eq!(ok("a.webp", &webp(30, 20)), Ok((ImageFormat::Webp, 30, 20)));
        assert_eq!(
            ok("big.png", &png(MAX_SIDE, 6_000)),
            Ok((ImageFormat::Png, MAX_SIDE, 6_000))
        );
    }

    #[test]
    fn the_extension_must_agree_with_the_bytes() {
        let jpeg = jpeg(10, 10);
        assert_eq!(
            check_image("a.png", &jpeg, jpeg.len() as u64),
            Err(ImageProblem::Invalid)
        );
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
        assert_eq!(
            check_image("a.png", svg, svg.len() as u64),
            Err(ImageProblem::Invalid)
        );
        assert_eq!(check_image("a.gif", b"GIF8", 4), Err(ImageProblem::Invalid));
        assert_eq!(check_image("a.png", b"", 0), Err(ImageProblem::Invalid));
    }

    #[test]
    fn other_types_are_unsupported() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
        for name in [
            "a.svg", "a.SVG", "a.avif", "a.heic", "a.heif", "a.bmp", "a.tiff", "a.tif", "a.ico",
            "a.txt", "png", "a",
        ] {
            assert_eq!(
                check_image(name, svg, svg.len() as u64),
                Err(ImageProblem::UnsupportedType),
                "{name}"
            );
        }
        // Even with real PNG bytes: the name decides the type.
        let png = png(10, 10);
        assert_eq!(
            check_image("a.ico", &png, png.len() as u64),
            Err(ImageProblem::UnsupportedType)
        );
        assert_eq!(
            check_image("a.ico", &ico(&[16]), 100),
            Err(ImageProblem::UnsupportedType)
        );
    }

    #[test]
    fn dimension_caps() {
        let bad = |bytes: Vec<u8>| check_image("a.png", &bytes, bytes.len() as u64);
        assert_eq!(bad(png(MAX_SIDE + 1, 10)), Err(ImageProblem::Invalid));
        assert_eq!(bad(png(10, MAX_SIDE + 1)), Err(ImageProblem::Invalid));
        assert_eq!(bad(png(0, 10)), Err(ImageProblem::Invalid));
        // 10 001 × 10 000 is over 100 megapixels; 10 000 × 10 000 is not.
        assert_eq!(bad(png(10_001, 10_000)), Err(ImageProblem::Invalid));
        assert!(bad(png(10_000, 10_000)).is_ok());
    }

    #[test]
    fn size_cap() {
        let head = png(10, 10);
        assert_eq!(
            check_image("a.png", &head, IMAGE_MAX + 1),
            Err(ImageProblem::TooLarge)
        );
        assert!(check_image("a.png", &head, IMAGE_MAX).is_ok());
        assert_eq!(ImageProblem::TooLarge.as_str(), "too_large");
        assert_eq!(ImageProblem::Invalid.as_str(), "invalid");
        assert_eq!(ImageProblem::UnsupportedType.as_str(), "unsupported_type");
    }

    #[test]
    fn storing_the_same_bytes_twice_keeps_one_file() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("media");
        let source = root.path().join("in.png");
        let bytes = png(5, 5);
        std::fs::write(&source, &bytes).unwrap();
        let first = store_file(&media, &source, ImageFormat::Png).unwrap();
        let sha: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(first.sha256, sha);
        assert_eq!(first.path, format!("{}/{sha}.png", &sha[..2]));
        assert_eq!(first.size, bytes.len() as u64);
        assert!(first.created_file);
        assert!(valid_media_path(&first.path));
        assert_eq!(std::fs::read(media.join(&first.path)).unwrap(), bytes);

        let again = root.path().join("again.png");
        std::fs::write(&again, &bytes).unwrap();
        let second = store_file(&media, &again, ImageFormat::Png).unwrap();
        assert_eq!(second.path, first.path);
        assert!(!second.created_file);
        // One file, no temporary folder left.
        let mut entries: Vec<_> = walk(&media);
        entries.sort();
        assert_eq!(entries, std::slice::from_ref(&first.path));
    }

    #[test]
    fn stored_files_lose_their_metadata_but_keep_the_upload_hash() {
        use crate::services::image_clean::{self, tests::all_metadata_jpeg};
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("media");
        let source = root.path().join("gps.jpg");
        let bytes = all_metadata_jpeg(false);
        std::fs::write(&source, &bytes).unwrap();
        let first = store_file(&media, &source, ImageFormat::Jpeg).unwrap();
        let sha: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(first.sha256, sha, "the hash of the uploaded bytes");
        assert_eq!(first.path, format!("{}/{sha}.jpg", &sha[..2]));
        assert!(first.created_file);
        let on_disk = std::fs::read(media.join(&first.path)).unwrap();
        assert_eq!(
            on_disk,
            image_clean::clean(ImageFormat::Jpeg, &bytes).unwrap()
        );
        assert!(!on_disk.windows(3).any(|w| w == b"GPS"));
        assert!(on_disk.len() < bytes.len());
        assert_eq!(first.size, on_disk.len() as u64, "the stored size");
        assert_eq!(image_clean::jpeg_orientation(&on_disk), Some(6));

        let second = store_file(&media, &source, ImageFormat::Jpeg).unwrap();
        assert_eq!(
            second,
            Stored {
                created_file: false,
                ..first.clone()
            }
        );
        assert_eq!(walk(&media), std::slice::from_ref(&first.path));
    }

    #[test]
    fn a_file_that_cannot_be_cleaned_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("media");
        let source = root.path().join("cut.jpg");
        // A valid header, then an APP1 segment longer than the file.
        let mut bytes = jpeg(5, 5);
        bytes.truncate(bytes.len() - 2);
        bytes.extend_from_slice(&[0xFF, 0xE1, 0xFF, 0xFF, b'E', b'x']);
        assert!(check_image("cut.jpg", &bytes, bytes.len() as u64).is_ok());
        std::fs::write(&source, &bytes).unwrap();
        let err = store_file(&media, &source, ImageFormat::Jpeg).unwrap_err();
        assert!(format!("{err:#}").contains("cannot clean"), "{err:#}");
        assert!(walk(&media).is_empty());
    }

    #[test]
    fn a_failed_store_leaves_nothing() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("media");
        assert!(store_file(&media, &root.path().join("missing"), ImageFormat::Png).is_err());
        assert!(walk(&media).is_empty());
        // The source is read before the media folder is touched.
        assert_eq!(std::fs::read_dir(&media).map_or(0, Iterator::count), 0);
    }

    fn walk(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return out;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                for inner in walk(&path) {
                    let name = path.file_name().unwrap().to_string_lossy();
                    out.push(format!("{name}/{inner}"));
                }
            } else {
                out.push(path.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
        out
    }

    #[tokio::test]
    async fn upsert_keeps_one_row_per_content() {
        let (_dir, db) = crate::db::test_db().await;
        let id = repo::users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let user = repo::users::find_by_id(&db.read, id)
            .await
            .unwrap()
            .unwrap();
        let sha = format!("ab{}", "0".repeat(62));
        let stored = Stored {
            path: format!("ab/{sha}.png"),
            sha256: sha,
            size: 10,
            created_file: true,
            turned: false,
        };
        let checked = Checked {
            format: ImageFormat::Png,
            width: 3,
            height: 2,
        };
        let mut tx = db.write.begin().await.unwrap();
        let first = upsert(&mut tx, &stored, &checked, "dir/first.png", &user)
            .await
            .unwrap();
        let second = upsert(&mut tx, &stored, &checked, "second.png", &user)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(first, second);
        let row: (String, String, i64, i64, i64, String, Option<i64>) = sqlx::query_as(
            "SELECT path, mime, size_bytes, width, height, original_name, uploaded_by FROM media",
        )
        .fetch_one(&db.read)
        .await
        .unwrap();
        assert_eq!(
            row,
            (
                stored.path.clone(),
                "image/png".to_string(),
                10,
                3,
                2,
                "first.png".to_string(),
                Some(user.id)
            )
        );
    }

    #[test]
    fn files_of_a_path_are_the_original_and_its_variants() {
        let sha = format!("ab{}", "0".repeat(62));
        assert_eq!(
            files_of(&format!("ab/{sha}.jpg")),
            [
                format!("ab/{sha}.jpg"),
                format!("ab/{sha}-640.webp"),
                format!("ab/{sha}-1280.webp"),
                format!("ab/{sha}-1920.webp"),
            ]
        );
        assert!(files_of("../x.png").is_empty());
    }

    /// A JPEG shown turned (orientation 5 to 8) is stored with its
    /// displayed size; the store reads the orientation of the cleaned file.
    #[tokio::test]
    async fn upsert_stores_the_displayed_size() {
        use crate::services::image_clean::tests::all_metadata_jpeg;
        let (dir, db) = crate::db::test_db().await;
        let id = repo::users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let user = repo::users::find_by_id(&db.read, id)
            .await
            .unwrap()
            .unwrap();
        let media = dir.path().join("media");
        let mut stored_ids = Vec::new();
        for (name, bytes) in [
            ("turned.jpg", all_metadata_jpeg(false)),
            ("plain.jpg", jpeg(8, 6)),
        ] {
            let source = dir.path().join(name);
            std::fs::write(&source, &bytes).unwrap();
            let stored = store_file(&media, &source, ImageFormat::Jpeg).unwrap();
            assert_eq!(stored.turned, name == "turned.jpg");
            let checked = check_image(name, &bytes, bytes.len() as u64).unwrap();
            assert_eq!((checked.width, checked.height), (8, 6));
            let mut tx = db.write.begin().await.unwrap();
            stored_ids.push(
                upsert(&mut tx, &stored, &checked, name, &user)
                    .await
                    .unwrap(),
            );
            tx.commit().await.unwrap();
        }
        let sizes: Vec<(i64, i64, i64)> =
            sqlx::query_as("SELECT width, height, clean FROM media ORDER BY id")
                .fetch_all(&db.read)
                .await
                .unwrap();
        assert_eq!(sizes, [(6, 8, 1), (8, 6, 1)]);
    }

    #[test]
    fn finds_media_urls_in_images_and_links() {
        let a = format!("aa/aa{}.png", "1".repeat(62));
        let b = format!("bb/bb{}.webp", "2".repeat(62));
        let json = serde_json::json!({"type": "doc", "content": [
            {"type": "image", "attrs": {"src": format!("/media/{a}")}},
            {"type": "image", "attrs": {"src": "https://x.y/a.png"}},
            {"type": "image", "attrs": {"src": "/media/../x.png"}},
            {"type": "paragraph", "content": [
                {"type": "text", "text": "x", "marks": [
                    {"type": "bold"},
                    {"type": "link", "attrs": {"href": format!(" /media/{b} ")}}
                ]},
                {"type": "text", "text": "y", "marks": [
                    {"type": "link", "attrs": {"href": format!("/media/{a}")}}
                ]}
            ]},
            // Variants are not content URLs.
            {"type": "image", "attrs": {"src": format!("/media/{}", variant_path(&a, 640))}},
            // Only image `src` counts, not other nodes' attributes.
            {"type": "embed", "attrs": {"src": format!("/media/{b}")}}
        ]})
        .to_string();
        assert_eq!(media_paths(&json), [a, b]);
        assert!(media_paths("{").is_empty());
    }

    /// After a purge commits, a file whose path has a media row again (an
    /// import stored the same bytes meanwhile) is kept.
    #[tokio::test]
    async fn files_with_a_row_are_not_removed() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::open(&root.path().join("db.sqlite"), &root.path().join("b"))
            .await
            .unwrap();
        let media_dir = root.path().join("media");
        let mut paths = Vec::new();
        for side in [4, 5] {
            let source = root.path().join(format!("{side}.png"));
            std::fs::write(&source, png(side, side)).unwrap();
            paths.push(store_file(&media_dir, &source, ImageFormat::Png).unwrap());
        }
        let mut conn = db.write.acquire().await.unwrap();
        repo::media::insert_or_get(
            &mut conn,
            &repo::media::NewMedia {
                sha256: &paths[0].sha256,
                path: &paths[0].path,
                mime: "image/png",
                size_bytes: 1,
                width: 4,
                height: 4,
                original_name: "4.png",
                uploaded_by: None,
                clean: true,
            },
        )
        .await
        .unwrap();
        drop(conn);
        remove_unused_files(
            &db,
            &media_dir,
            paths.iter().map(|p| p.path.clone()).collect(),
        )
        .await;
        assert!(media_dir.join(&paths[0].path).is_file());
        assert!(!media_dir.join(&paths[1].path).exists());
    }

    /// The check and the unlink happen under the write connection: while
    /// an import's transaction is open (it holds that connection), the
    /// removal waits, and once the transaction commits a row for the path
    /// the file is kept.
    #[tokio::test]
    async fn removal_waits_for_an_open_write_transaction() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::open(&root.path().join("db.sqlite"), &root.path().join("b"))
            .await
            .unwrap();
        let media_dir = root.path().join("media");
        let source = root.path().join("4.png");
        std::fs::write(&source, png(4, 4)).unwrap();
        let stored = store_file(&media_dir, &source, ImageFormat::Png).unwrap();

        // An import's transaction: the row is written but not committed yet.
        let mut tx = db.write.begin().await.unwrap();
        repo::media::insert_or_get(
            &mut tx,
            &repo::media::NewMedia {
                sha256: &stored.sha256,
                path: &stored.path,
                mime: "image/png",
                size_bytes: 1,
                width: 4,
                height: 4,
                original_name: "4.png",
                uploaded_by: None,
                clean: true,
            },
        )
        .await
        .unwrap();

        // A purge that committed just before now removes its unused files.
        let removal = tokio::spawn({
            let (db, media_dir, path) = (db.clone(), media_dir.clone(), stored.path.clone());
            async move { remove_unused_files(&db, &media_dir, vec![path]).await }
        });
        // Give a removal that does not wait for the write connection ample
        // time to see no committed row and unlink the file.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !removal.is_finished(),
            "the removal must wait for the write connection"
        );
        assert!(media_dir.join(&stored.path).is_file());

        tx.commit().await.unwrap();
        removal.await.unwrap();
        assert!(
            media_dir.join(&stored.path).is_file(),
            "a file whose row was committed meanwhile is kept"
        );
    }
}
