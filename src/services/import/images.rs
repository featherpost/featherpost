//! The entry file read, its images resolved and checked (type, size,
//! metadata, GPS), and converted again with the final URLs. Blocking
//! code.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use anyhow::Context;

use crate::render::markdown::{self, Converted, MD_FILE_MAX, MarkdownError, Resolved};
use crate::services::image_clean;
use crate::services::media::{self, Checked, IMAGE_MAX, ImageFormat, ImageProblem, MAX_IMAGES};
use crate::services::{ServiceError, staging};

use super::refused;
use super::resolve::{FileIndex, Resolution, folder, resolve};
use super::session::FILES;
use super::{ImageRow, Outcome, Target};

/// Bytes of an image read for its checks: enough for the header, the
/// dimensions of nearly every file and the EXIF block (at most 64 KiB, at
/// the start).
const HEAD_BYTES: u64 = 256 * 1024;

/// A media URL of the real length, for analysis (nothing is stored yet).
pub(super) const PLACEHOLDER_URL: &str =
    "/media/00/0000000000000000000000000000000000000000000000000000000000000000.png";

/// One image reference of the entry file, in document order.
#[derive(Clone, Debug)]
pub(super) struct RefRecord {
    /// As written.
    pub reference: String,
    pub resolution: Resolution,
}

/// A session image the post uses that passed the checks.
#[derive(Clone, Debug)]
pub(super) struct FoundImage {
    pub path: String,
    pub checked: Checked,
}

/// The entry file read and its image references resolved and checked.
pub(super) struct Prepared {
    md: Vec<u8>,
    target: Target,
    pub refs: Vec<RefRecord>,
    /// The check of each distinct local file referenced.
    checks: HashMap<String, Result<Checked, ImageProblem>>,
    /// Accepted images, distinct, in order of first use.
    pub images: Vec<FoundImage>,
    /// JPEG files (of `images`) carrying a GPS location.
    pub gps: Vec<String>,
}

impl Prepared {
    /// The outcome of reference `i`.
    fn outcome(&self, record: &RefRecord) -> Outcome {
        match &record.resolution {
            Resolution::Local { path, case } => match self.checks.get(path) {
                Some(Ok(_)) if *case => Outcome::Case,
                Some(Ok(_)) => Outcome::Stored,
                Some(Err(ImageProblem::UnsupportedType)) => Outcome::UnsupportedType,
                Some(Err(ImageProblem::TooLarge)) => Outcome::TooLarge,
                Some(Err(ImageProblem::Invalid)) | None => Outcome::Invalid,
            },
            Resolution::External(_) => Outcome::External,
            Resolution::Missing { .. } => Outcome::Missing,
            Resolution::UnsupportedType => Outcome::UnsupportedType,
            Resolution::UnsupportedSource => Outcome::UnsupportedSource,
        }
    }

    /// One report row per reference.
    pub fn rows(&self) -> Vec<ImageRow> {
        self.refs
            .iter()
            .map(|r| ImageRow {
                reference: r.reference.clone(),
                found: match &r.resolution {
                    Resolution::Local { path, .. } => Some(path.clone()),
                    _ => None,
                },
                outcome: self.outcome(r),
                resolved: match &r.resolution {
                    Resolution::Missing { resolved } => resolved.clone(),
                    _ => None,
                },
            })
            .collect()
    }
}

fn markdown_error(err: MarkdownError) -> ServiceError {
    match err {
        MarkdownError::TooLarge => refused("error.import_md_too_large"),
        MarkdownError::TooLong => refused("error.import_too_long"),
    }
}

/// The About page takes its title from a leading h1 whatever follows; a
/// post only from the file's single h1.
fn leading_h1_is_title(target: Target) -> bool {
    target == Target::About
}

/// Read the entry file of a Markdown session and resolve and check every
/// image it references. More than [`MAX_IMAGES`] distinct local images is
/// refused before any is read. [`convert_with`] reads the file for the same
/// `target`.
pub(super) fn prepare(
    dir: &Path,
    files: &[String],
    entry: &str,
    target: Target,
) -> Result<Prepared, ServiceError> {
    let files_dir = dir.join(FILES);
    let entry_path = files_dir.join(entry);
    let size = std::fs::metadata(&entry_path)
        .with_context(|| format!("cannot read {}", entry_path.display()))?
        .len();
    if size > MD_FILE_MAX as u64 {
        return Err(refused("error.import_md_too_large"));
    }
    let md = std::fs::read(&entry_path)
        .with_context(|| format!("cannot read {}", entry_path.display()))?;
    let index = FileIndex::new(files);
    let entry_dir = folder(entry);
    let mut refs = Vec::new();
    let mut cache: HashMap<(String, bool), Resolution> = HashMap::new();
    markdown::convert(
        &md,
        &mut |image| {
            let resolution = cache
                .entry((image.src.to_string(), image.wikilink))
                .or_insert_with(|| resolve(&index, entry_dir, image))
                .clone();
            let out = match &resolution {
                Resolution::Local { .. } => Resolved::Src(PLACEHOLDER_URL.to_string()),
                Resolution::External(url) => Resolved::Src(url.clone()),
                _ => Resolved::Missing {
                    reference: image.src.to_string(),
                },
            };
            refs.push(RefRecord {
                reference: image.src.trim().to_string(),
                resolution,
            });
            out
        },
        &markdown::Options {
            missing_label: &|r| format!("Missing image: {r}"),
            leading_h1_is_title: leading_h1_is_title(target),
        },
    )
    .map_err(markdown_error)?;

    let mut distinct: Vec<&str> = Vec::new();
    let mut seen = HashSet::new();
    for r in &refs {
        if let Resolution::Local { path, .. } = &r.resolution
            && seen.insert(path.as_str())
        {
            distinct.push(path);
        }
    }
    if distinct.len() > MAX_IMAGES {
        return Err(refused("error.import_too_many_images"));
    }
    let (mut checks, mut images, mut gps) = (HashMap::new(), Vec::new(), Vec::new());
    for path in distinct {
        let (check, has_gps) = check_file(&files_dir.join(path), path)?;
        if let Ok(checked) = check {
            images.push(FoundImage {
                path: path.to_string(),
                checked,
            });
            if has_gps {
                gps.push(path.to_string());
            }
        }
        checks.insert(path.to_string(), check);
    }
    Ok(Prepared {
        md,
        target,
        refs,
        checks,
        images,
        gps,
    })
}

/// Check one session image; also whether it is a JPEG with a GPS
/// location.
fn check_file(
    path: &Path,
    name: &str,
) -> Result<(Result<Checked, ImageProblem>, bool), ServiceError> {
    let size = std::fs::metadata(path)
        .with_context(|| format!("cannot read {}", path.display()))?
        .len();
    if size > IMAGE_MAX {
        return Ok((media::check_image(name, &[], size), false));
    }
    // The whole file may be read and cleaned in memory: not while the
    // media job decodes an image (`staging::IMAGE_WORK`), one file at a
    // time.
    let _work = staging::image_work_permit_blocking()?;
    let read = |limit: u64| -> Result<Vec<u8>, ServiceError> {
        let file =
            std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let mut bytes = Vec::new();
        file.take(limit)
            .read_to_end(&mut bytes)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Ok(bytes)
    };
    let head = read(HEAD_BYTES)?;
    let mut check = media::check_image(name, &head, size);
    // A JPEG's size can come after long metadata: only then is the whole
    // file (at most 20 MiB) read.
    if check == Err(ImageProblem::Invalid) && size > HEAD_BYTES {
        check = media::check_image(name, &read(IMAGE_MAX)?, size);
    }
    // Storing removes the metadata blocks; a file whose blocks cannot be
    // parsed would fail there, so it is invalid here.
    if let Ok(checked) = check {
        let whole;
        let bytes = if size > HEAD_BYTES {
            whole = read(IMAGE_MAX)?;
            &whole
        } else {
            &head
        };
        if image_clean::clean(checked.format, bytes).is_err() {
            check = Err(ImageProblem::Invalid);
        }
    }
    let gps = matches!(
        check,
        Ok(Checked {
            format: ImageFormat::Jpeg,
            ..
        })
    ) && jpeg_has_gps(&head);
    Ok((check, gps))
}

/// Convert the entry again with the final image URLs: `urls` maps each
/// accepted image's path to its URL; every other reference but an
/// external one becomes a "missing image" box with `missing_label`.
pub(super) fn convert_with(
    prepared: &Prepared,
    urls: &HashMap<String, String>,
    missing_label: &dyn Fn(&str) -> String,
) -> Result<Converted, ServiceError> {
    let mut i = 0;
    markdown::convert(
        &prepared.md,
        &mut |image| {
            let record = prepared.refs.get(i);
            i += 1;
            let missing = || Resolved::Missing {
                reference: image.src.trim().to_string(),
            };
            match record.map(|r| (&r.resolution, prepared.outcome(r))) {
                Some((Resolution::Local { path, .. }, Outcome::Stored | Outcome::Case)) => urls
                    .get(path)
                    .map_or_else(missing, |u| Resolved::Src(u.clone())),
                Some((Resolution::External(url), _)) => Resolved::Src(url.clone()),
                _ => missing(),
            }
        },
        &markdown::Options {
            missing_label,
            leading_h1_is_title: leading_h1_is_title(prepared.target),
        },
    )
    .map_err(markdown_error)
}

/// Whether a JPEG's EXIF block (APP1 `Exif\0\0`) has a GPS IFD pointer
/// (tag 0x8825) in IFD0. Only the segments before the image data are
/// read, each at most 64 KiB; anything malformed is `false`.
pub(super) fn jpeg_has_gps(bytes: &[u8]) -> bool {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    let mut i = 2;
    for _ in 0..64 {
        while bytes.get(i) == Some(&0xFF) && bytes.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        if bytes.get(i) != Some(&0xFF) {
            return false;
        }
        let Some(&marker) = bytes.get(i + 1) else {
            return false;
        };
        i += 2;
        match marker {
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => return false,
            _ => {}
        }
        let Some(len) = bytes
            .get(i..i + 2)
            .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
        else {
            return false;
        };
        let Some(data) = bytes.get(i + 2..i + len.max(2)) else {
            return false;
        };
        if marker == 0xE1
            && let Some(tiff) = data.strip_prefix(b"Exif\0\0")
        {
            return tiff_has_gps(tiff);
        }
        i += len.max(2);
    }
    false
}

/// Whether IFD0 of a TIFF block holds a GPS IFD pointer (tag 0x8825).
fn tiff_has_gps(tiff: &[u8]) -> bool {
    image_clean::ifd0_entries(tiff).is_some_and(|entries| entries.iter().any(|e| e.0 == 0x8825))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg_with_app1(app1: &[u8]) -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE1];
        b.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(app1);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    }

    fn tiff(big_endian: bool, tags: &[u16]) -> Vec<u8> {
        let mut t: Vec<u8> = if big_endian {
            b"MM\x00\x2a\x00\x00\x00\x08".to_vec()
        } else {
            b"II\x2a\x00\x08\x00\x00\x00".to_vec()
        };
        let n = tags.len() as u16;
        t.extend_from_slice(&if big_endian {
            n.to_be_bytes()
        } else {
            n.to_le_bytes()
        });
        for tag in tags {
            t.extend_from_slice(&if big_endian {
                tag.to_be_bytes()
            } else {
                tag.to_le_bytes()
            });
            t.extend_from_slice(&[0; 10]);
        }
        t
    }

    #[test]
    fn gps_is_found_in_the_exif_block_only() {
        let exif = |t: Vec<u8>| {
            let mut a = b"Exif\0\0".to_vec();
            a.extend(t);
            jpeg_with_app1(&a)
        };
        assert!(jpeg_has_gps(&exif(tiff(false, &[0x010F, 0x8825]))));
        assert!(jpeg_has_gps(&exif(tiff(true, &[0x8825]))));
        assert!(!jpeg_has_gps(&exif(tiff(false, &[0x010F]))));
        // Malformed: never an error, never a warning.
        let mut cut = exif(tiff(false, &[0x8825]));
        cut.truncate(20);
        assert!(!jpeg_has_gps(&cut));
        assert!(!jpeg_has_gps(&exif(b"XX\x2a\x00".to_vec())));
        let mut far = tiff(false, &[]);
        far[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!jpeg_has_gps(&exif(far)));
        assert!(!jpeg_has_gps(b"\xFF\xD8\xFF"));
        assert!(!jpeg_has_gps(b"\x89PNG"));
        // XMP in APP1 is not EXIF.
        assert!(!jpeg_has_gps(&jpeg_with_app1(
            b"http://ns.adobe.com/xap/1.0/\0"
        )));
        // The pointer after the image data starts is not read.
        let mut late = vec![0xFF, 0xD8, 0xFF, 0xDA, 0, 2];
        late.extend(exif(tiff(false, &[0x8825])));
        assert!(!jpeg_has_gps(&late));
    }

    #[test]
    fn images_are_checked_from_their_head_unless_the_size_comes_late() {
        let dir = tempfile::tempdir().unwrap();
        // A JPEG whose size marker comes after 300 KiB of metadata.
        let mut late = vec![0xFF, 0xD8];
        for _ in 0..5 {
            late.extend_from_slice(&[0xFF, 0xE2, 0xFF, 0xFF]);
            late.extend(std::iter::repeat_n(0u8, 0xFFFD));
        }
        late.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08, 0, 7, 0, 9]);
        late.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9]);
        assert!(late.len() as u64 > HEAD_BYTES);
        let path = dir.path().join("late.jpg");
        std::fs::write(&path, &late).unwrap();
        let (check, gps) = check_file(&path, "late.jpg").unwrap();
        let checked = check.unwrap();
        assert_eq!((checked.width, checked.height), (9, 7));
        assert!(!gps);
        // A file that is not an image stays invalid.
        let path = dir.path().join("fake.png");
        std::fs::write(&path, vec![b'x'; 300 * 1024]).unwrap();
        assert_eq!(
            check_file(&path, "fake.png").unwrap().0,
            Err(ImageProblem::Invalid)
        );
    }

    /// A file whose header reads fine but whose metadata blocks cannot be
    /// parsed would fail when stored (it cannot be cleaned): it is invalid
    /// in the report already.
    #[test]
    fn images_that_cannot_be_cleaned_are_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let mut cut = crate::services::images::fixtures::jpeg(9, 7);
        cut.truncate(cut.len() - 2);
        cut.extend_from_slice(&[0xFF, 0xE1, 0xFF, 0xFF, b'E', b'x']);
        let path = dir.path().join("cut.jpg");
        std::fs::write(&path, &cut).unwrap();
        assert_eq!(
            check_file(&path, "cut.jpg").unwrap().0,
            Err(ImageProblem::Invalid)
        );
        // The same header with its end in place is fine.
        let path = dir.path().join("ok.jpg");
        std::fs::write(&path, crate::services::images::fixtures::jpeg(9, 7)).unwrap();
        assert!(check_file(&path, "ok.jpg").unwrap().0.is_ok());
    }
}
