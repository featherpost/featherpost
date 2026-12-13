//! What an upload holds: the entry file and kind, the Markdown bundle
//! unpacked into the session, image references resolved against it, and
//! the report. Blocking code: called on blocking threads.

use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::Context;
use unicode_normalization::UnicodeNormalization;

use super::session::{FILES, Meta, Unpacked};
use super::{
    Counts, FrontMatterReport, HtmlReport, ImageRow, Kind, LIST_MAX, MARKDOWN_BUNDLE_EXTENSIONS,
    Outcome, Report, Truncated, html_refs,
};
use crate::render::doc::{self, LinkKind};
use crate::render::front_matter::{FrontMatter, Warning};
use crate::render::markdown::{self, Converted, ImageRef, MD_FILE_MAX, MarkdownError, Resolved};
use crate::services::html_posts::{self, HTML_ZIP_LIMITS};
use crate::services::image_clean;
use crate::services::media::{self, Checked, IMAGE_MAX, ImageFormat, ImageProblem, MAX_IMAGES};
use crate::services::posts::{MAX_TAG_CHARS, MAX_TITLE_CHARS};
use crate::services::{ServiceError, staging};
use fp_theme::archive;

/// Bytes of an image read for its checks: enough for the header, the
/// dimensions of nearly every file and the EXIF block (at most 64 KiB, at
/// the start).
const HEAD_BYTES: u64 = 256 * 1024;

/// A media URL of the real length, for analysis (nothing is stored yet).
const PLACEHOLDER_URL: &str =
    "/media/00/0000000000000000000000000000000000000000000000000000000000000000.png";

pub(super) fn refused(key: &'static str) -> ServiceError {
    ServiceError::Refused { key, detail: None }
}

/// The file name of an upload, without any folder a browser may send.
pub(super) fn base_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name).trim()
}

/// The lower-case extension of a path (`""` when it has none).
pub(super) fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

pub(super) fn is_markdown(path: &str) -> bool {
    matches!(extension(path).as_str(), "md" | "markdown")
}

pub(super) fn is_html(path: &str) -> bool {
    matches!(extension(path).as_str(), "html" | "htm")
}

pub(super) fn is_image_name(path: &str) -> bool {
    matches!(
        extension(path).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp"
    )
}

/// The kind an entry file gives.
pub(super) fn kind_of(entry: &str) -> Kind {
    if is_html(entry) {
        Kind::Html
    } else {
        Kind::Markdown
    }
}

/// The file name without its extension, at most 200 characters.
pub(super) fn stem(name: &str) -> String {
    let name = base_name(name);
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    stem.trim().chars().take(MAX_TITLE_CHARS).collect()
}

/// The file name a single Markdown upload is kept under in `files/`.
pub(super) fn entry_name(upload_name: &str) -> String {
    let name: String = base_name(upload_name)
        .nfc()
        .map(|c| if c.is_control() || c == ':' { '_' } else { c })
        .collect();
    if name.starts_with('.') || name.is_empty() {
        "post.md".to_string()
    } else {
        name
    }
}

/// A listing without the paths equal to an earlier one but for case
/// (archive order kept).
pub(super) fn without_case_twins(paths: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|p| seen.insert(p.to_lowercase()))
        .collect()
}

/// Every Markdown and HTML file of a listing, sorted: the entry choices.
pub(super) fn candidates(paths: &[String]) -> Vec<String> {
    let mut out: Vec<String> = paths
        .iter()
        .filter(|p| is_markdown(p) || is_html(p))
        .cloned()
        .collect();
    out.sort();
    out
}

/// The kind and entry file of a zip from its file list, and whether the
/// rule had to pick among several files. `None` when it has neither
/// Markdown nor HTML files.
pub(super) fn choose_entry(paths: &[String]) -> Option<(Kind, String, bool)> {
    let mut sorted: Vec<&String> = paths.iter().collect();
    sorted.sort();
    let at_root = |p: &&&String| !p.contains('/');
    let stem_is = |p: &str, want: &str| {
        p.rsplit_once('.')
            .is_some_and(|(s, _)| s.eq_ignore_ascii_case(want))
    };
    // 2. index.html at the root: HTML.
    for index in ["index.html", "index.htm"] {
        if let Some(p) = sorted.iter().filter(at_root).find(|p| p.as_str() == index) {
            return Some((Kind::Html, p.to_string(), false));
        }
    }
    for index in ["index.html", "index.htm"] {
        if let Some(p) = sorted
            .iter()
            .filter(at_root)
            .find(|p| p.eq_ignore_ascii_case(index))
        {
            return Some((Kind::Html, p.to_string(), false));
        }
    }
    // 3. Markdown.
    let md: Vec<&String> = sorted.iter().copied().filter(|p| is_markdown(p)).collect();
    if !md.is_empty() {
        for want in ["index", "readme"] {
            if let Some(p) = md
                .iter()
                .filter(|p| !p.contains('/'))
                .find(|p| stem_is(p, want))
            {
                return Some((Kind::Markdown, p.to_string(), false));
            }
        }
        let root: Vec<&&String> = md.iter().filter(|p| !p.contains('/')).collect();
        return Some(match (root.len(), md.len()) {
            (1, _) => (Kind::Markdown, root[0].to_string(), false),
            (0, 1) => (Kind::Markdown, md[0].to_string(), false),
            (0, _) => (Kind::Markdown, md[0].to_string(), true),
            _ => (Kind::Markdown, root[0].to_string(), true),
        });
    }
    // 4. HTML without an index page.
    let html: Vec<&String> = sorted.iter().copied().filter(|p| is_html(p)).collect();
    let root: Vec<&&String> = html.iter().filter(|p| !p.contains('/')).collect();
    match (root.len(), html.len()) {
        (_, 0) => None,
        (1, _) => Some((Kind::Html, root[0].to_string(), false)),
        (0, n) => Some((Kind::Html, html[0].to_string(), n > 1)),
        _ => Some((Kind::Html, root[0].to_string(), true)),
    }
}

/// Write at most `cap` bytes of `reader` to `target` (folders created).
fn write_capped(target: &Path, reader: &mut dyn Read, cap: u64) -> anyhow::Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let mut file = std::fs::File::create(target)
        .with_context(|| format!("cannot write {}", target.display()))?;
    std::io::copy(&mut reader.take(cap), &mut file)
        .with_context(|| format!("cannot write {}", target.display()))?;
    Ok(())
}

/// Unpack the Markdown files and images of the zip at `upload` into
/// `files_dir`; other files are skipped and listed. A Markdown file keeps
/// at most one byte past [`MD_FILE_MAX`] and an image one byte past
/// [`IMAGE_MAX`], enough for the checks to refuse them. A path equal to an
/// earlier one but for case is skipped, so the result does not depend on
/// the file system.
pub(super) fn unpack_markdown(upload: &Path, files_dir: &Path) -> Result<Unpacked, ServiceError> {
    std::fs::create_dir_all(files_dir)
        .with_context(|| format!("cannot create {}", files_dir.display()))?;
    let file =
        std::fs::File::open(upload).with_context(|| format!("cannot open {}", upload.display()))?;
    let (mut files, mut skipped) = (Vec::new(), Vec::new());
    let mut seen = HashSet::new();
    archive::visit_zip(BufReader::new(file), &HTML_ZIP_LIMITS, |path, reader| {
        if !MARKDOWN_BUNDLE_EXTENSIONS.contains(&extension(path).as_str())
            || !seen.insert(path.to_lowercase())
        {
            skipped.push(path.to_string());
            return Ok::<(), ServiceError>(());
        }
        let cap = if is_markdown(path) {
            MD_FILE_MAX as u64 + 1
        } else {
            IMAGE_MAX + 1
        };
        write_capped(&files_dir.join(path), reader, cap)?;
        files.push(path.to_string());
        Ok(())
    })?;
    skipped.sort();
    Ok(Unpacked { files, skipped })
}

/// How one image reference resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Resolution {
    /// A file of the session (`case`: matched ignoring case).
    Local {
        path: String,
        case: bool,
    },
    External(String),
    /// Not in the session; `resolved` is where it would be.
    Missing {
        resolved: Option<String>,
    },
    UnsupportedType,
    UnsupportedSource,
}

/// The session's files, for resolving references.
struct FileIndex<'a> {
    exact: HashSet<&'a str>,
    /// Lower-case path → paths.
    lower: HashMap<String, Vec<&'a str>>,
    /// Lower-case file name → paths.
    by_name: HashMap<String, Vec<&'a str>>,
    /// No file is in a folder: the files were picked one by one, so their
    /// folders were lost.
    flat: bool,
}

impl<'a> FileIndex<'a> {
    fn new(files: &'a [String]) -> Self {
        let mut index = Self {
            exact: HashSet::new(),
            lower: HashMap::new(),
            by_name: HashMap::new(),
            flat: files.iter().all(|f| !f.contains('/')),
        };
        for f in files {
            index.exact.insert(f);
            index.lower.entry(f.to_lowercase()).or_default().push(f);
            let name = f.rsplit('/').next().unwrap_or(f).to_lowercase();
            index.by_name.entry(name).or_default().push(f);
        }
        index
    }
}

/// Decode `%XX` escapes once; the input is kept when the result is not
/// UTF-8.
fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 3 <= b.len()
            && let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Whether `s` starts with a URL scheme (`data:`, `file:`, `C:`…).
fn has_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn is_http(s: &str) -> bool {
    let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// `path` joined to the folder `base` with `.`, `..` and empty segments
/// resolved; `None` when it climbs above the root.
pub(super) fn normalize(base: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = if path.starts_with('/') {
        Vec::new()
    } else {
        base.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            seg => parts.push(seg),
        }
    }
    Some(parts.join("/"))
}

/// The folder of a path (`""` at the root).
pub(super) fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Resolve an image reference against the session's files (spec rules).
fn resolve(index: &FileIndex, entry_dir: &str, image: &ImageRef) -> Resolution {
    let raw = image.src.trim();
    let raw = raw
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(raw)
        .trim();
    if is_http(raw) {
        // Only what the renderer keeps is external; the rest would become
        // a missing image in the draft.
        return if image.wikilink || doc::link_kind(raw) != Some(LinkKind::External) {
            Resolution::UnsupportedSource
        } else {
            Resolution::External(raw.to_string())
        };
    }
    if raw.starts_with("//") || raw.starts_with("\\\\") || has_scheme(raw) {
        return Resolution::UnsupportedSource;
    }
    let path = raw.split(['?', '#']).next().unwrap_or("");
    let path: String = if image.wikilink {
        path.nfc().collect()
    } else {
        percent_decode(path).nfc().collect()
    };
    if path.trim().is_empty() {
        return Resolution::Missing { resolved: None };
    }
    let base = if image.wikilink { "" } else { entry_dir };
    let Some(resolved) = normalize(base, &path) else {
        return Resolution::UnsupportedSource;
    };
    if resolved.is_empty() {
        return Resolution::Missing { resolved: None };
    }
    if !is_image_name(&resolved) {
        return Resolution::UnsupportedType;
    }
    if image.wikilink {
        return resolve_by_name(index, &resolved);
    }
    if index.exact.contains(resolved.as_str()) {
        return Resolution::Local {
            path: resolved,
            case: false,
        };
    }
    if let Some([only]) = index.lower.get(&resolved.to_lowercase()).map(Vec::as_slice) {
        return Resolution::Local {
            path: only.to_string(),
            case: true,
        };
    }
    if index.flat
        && let Some((_, name)) = resolved.rsplit_once('/')
        && let Some(found) = resolve_flat(index, name)
    {
        return found;
    }
    Resolution::Missing {
        resolved: Some(resolved),
    }
}

/// In a flat upload, the one file named `name` (exact case first).
fn resolve_flat(index: &FileIndex, name: &str) -> Option<Resolution> {
    let candidates = index.by_name.get(&name.to_lowercase())?;
    let exact: Vec<&str> = candidates.iter().copied().filter(|p| *p == name).collect();
    match (exact.as_slice(), candidates.as_slice()) {
        ([only], _) => Some(Resolution::Local {
            path: only.to_string(),
            case: false,
        }),
        ([], [only]) => Some(Resolution::Local {
            path: only.to_string(),
            case: true,
        }),
        _ => None,
    }
}

/// `![[name]]`: a file of that name anywhere, the shortest path first;
/// exact case first, else ignoring case.
fn resolve_by_name(index: &FileIndex, name: &str) -> Resolution {
    let file = name.rsplit('/').next().unwrap_or(name).to_lowercase();
    let suffix = format!("/{name}");
    let candidates = index.by_name.get(&file).map(Vec::as_slice).unwrap_or(&[]);
    fn shortest(matches: Vec<&str>) -> Option<&str> {
        matches.into_iter().min_by_key(|p| (p.len(), *p))
    }
    let exact = candidates
        .iter()
        .copied()
        .filter(|p| *p == name || p.ends_with(&suffix))
        .collect();
    if let Some(p) = shortest(exact) {
        return Resolution::Local {
            path: p.to_string(),
            case: false,
        };
    }
    let (name_l, suffix_l) = (name.to_lowercase(), suffix.to_lowercase());
    let folded = candidates
        .iter()
        .copied()
        .filter(|p| {
            let l = p.to_lowercase();
            l == name_l || l.ends_with(&suffix_l)
        })
        .collect();
    match shortest(folded) {
        Some(p) => Resolution::Local {
            path: p.to_string(),
            case: true,
        },
        None => Resolution::Missing {
            resolved: Some(name.to_string()),
        },
    }
}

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

/// Read the entry file of a Markdown session and resolve and check every
/// image it references. More than [`MAX_IMAGES`] distinct local images is
/// refused before any is read.
pub(super) fn prepare(dir: &Path, files: &[String], entry: &str) -> Result<Prepared, ServiceError> {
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
        &markdown::Options { missing_label },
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

/// Parse a front matter `date`: RFC 3339, else a local date and time
/// (`YYYY-MM-DD[ HH:MM[:SS]]`, also with `T`) in the site time zone.
pub(super) fn parse_date(raw: &str, tz: &jiff::tz::TimeZone) -> Option<jiff::Timestamp> {
    let raw = raw.trim();
    if let Ok(ts) = raw.parse::<jiff::Timestamp>() {
        return Some(ts);
    }
    let dt = raw.parse::<jiff::civil::DateTime>().ok()?;
    tz.to_timestamp(dt).ok()
}

/// What the draft gets from a converted Markdown file.
#[derive(Clone, Debug)]
pub(super) struct DraftFields {
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub slug: Option<String>,
    pub published_at: Option<jiff::Timestamp>,
    pub warnings: Vec<String>,
}

/// Title (front matter, leading h1, file name; cut to 200), summary, tags
/// (each cut to 50), the front matter slug, and the date when it is in
/// the past. Warnings for a cut title or tag and an unusable date.
pub(super) fn draft_fields(
    converted: &Converted,
    upload_name: &str,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
) -> DraftFields {
    let mut warnings = Vec::new();
    let title = converted
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or_else(|| stem(upload_name), str::to_string);
    let title = if title.chars().count() > MAX_TITLE_CHARS {
        warnings.push("import.warn_title_cut".to_string());
        title
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect::<String>()
            .trim_end()
            .to_string()
    } else {
        title
    };
    let front = &converted.front;
    let published_at = front
        .date
        .as_deref()
        .and_then(|raw| match parse_date(raw, tz) {
            Some(at) if at <= now => Some(at),
            Some(_) => {
                warnings.push("import.warn_date_future".to_string());
                None
            }
            None => {
                warnings.push("import.warn_date_invalid".to_string());
                None
            }
        });
    if front.tags.iter().any(|t| t.chars().count() > MAX_TAG_CHARS) {
        warnings.push("import.warn_tag_cut".to_string());
    }
    DraftFields {
        title,
        summary: front.summary.clone().unwrap_or_default(),
        tags: front
            .tags
            .iter()
            .map(|t| t.chars().take(MAX_TAG_CHARS).collect())
            .collect(),
        slug: front.slug.clone(),
        published_at,
        warnings,
    }
}

/// At most [`LIST_MAX`] items; the rest are counted in `dropped`.
pub(super) fn cap<T>(mut list: Vec<T>, dropped: &mut u32) -> Vec<T> {
    if list.len() > LIST_MAX {
        *dropped = u32::try_from(list.len() - LIST_MAX).unwrap_or(u32::MAX);
        list.truncate(LIST_MAX);
    }
    list
}

/// Two lists merged, sorted, without duplicates.
fn merged(a: &[String], b: &[String]) -> Vec<String> {
    let mut out: Vec<String> = a.iter().chain(b).cloned().collect();
    out.sort();
    out.dedup();
    out
}

fn front_report(front: &FrontMatter, truncated: &mut Truncated) -> FrontMatterReport {
    FrontMatterReport {
        format: front.format.map(|f| match f {
            crate::render::front_matter::Format::Yaml => "yaml".to_string(),
            crate::render::front_matter::Format::Toml => "toml".to_string(),
        }),
        used: front.used.clone(),
        ignored: cap(front.ignored.clone(), &mut truncated.front_ignored),
        warnings: front
            .warnings
            .iter()
            .map(|w| {
                match w {
                    Warning::Unterminated => "import.front_unterminated",
                    Warning::TooLarge => "import.front_too_large",
                    Warning::Malformed => "import.front_malformed",
                    Warning::SummaryCut => "import.front_summary_cut",
                    Warning::TagsCut => "import.front_tags_cut",
                }
                .to_string()
            })
            .collect(),
    }
}

/// The analysis of a session: its report, and the slug its front matter
/// asks for (checked against the database by the caller).
pub(super) struct Analysis {
    pub report: Report,
    pub front_slug: Option<String>,
}

/// Analyse the session in `dir` as `meta` describes it (kind and entry
/// set; a Markdown session unpacked).
pub(super) fn analyse(
    dir: &Path,
    meta: &Meta,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
) -> Result<Analysis, ServiceError> {
    let entry = meta
        .entry
        .clone()
        .ok_or_else(|| anyhow::anyhow!("import session without an entry"))?;
    let mut truncated = Truncated::default();
    let mut warnings = Vec::new();
    let several_entries = meta.auto_several && !meta.entry_chosen;
    if several_entries {
        warnings.push("import.warn_several_entries".to_string());
    }
    let base = Report {
        name: meta.name.clone(),
        kind: meta.kind.unwrap_or(Kind::Markdown),
        size_bytes: meta.size,
        file_count: meta.file_count,
        entry: entry.clone(),
        // Not capped: the select must offer every file `set_entry` takes
        // (at most the zip's 2 000 entries).
        candidates: meta.candidates.clone(),
        several_entries,
        title: None,
        images: Vec::new(),
        counts: Counts::default(),
        links_external: Vec::new(),
        links_dropped: Vec::new(),
        skipped: Vec::new(),
        other_markdown: Vec::new(),
        raw_html_removed: 0,
        front: FrontMatterReport::default(),
        html: None,
        warnings: Vec::new(),
        gps: Vec::new(),
        unused_added: cap(meta.unused_added.clone(), &mut truncated.unused_added),
        truncated: Truncated::default(),
    };
    match meta.kind {
        Some(Kind::Html) => analyse_html(dir, meta, &entry, base, warnings, truncated),
        _ => analyse_markdown(dir, meta, &entry, base, warnings, truncated, tz, now),
    }
}

#[expect(clippy::too_many_arguments, reason = "the parts of one report")]
fn analyse_markdown(
    dir: &Path,
    meta: &Meta,
    entry: &str,
    mut report: Report,
    mut warnings: Vec<String>,
    mut truncated: Truncated,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
) -> Result<Analysis, ServiceError> {
    let unpacked = meta
        .unpacked
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Markdown import session not unpacked"))?;
    let prepared = prepare(dir, &unpacked.files, entry)?;
    let urls = prepared
        .images
        .iter()
        .map(|i| (i.path.clone(), PLACEHOLDER_URL.to_string()))
        .collect();
    let converted = convert_with(&prepared, &urls, &|r| format!("Missing image: {r}"))?;
    let fields = draft_fields(&converted, &meta.name, tz, now);
    if converted.invalid_utf8 {
        warnings.push("import.warn_invalid_utf8".to_string());
    }
    warnings.extend(fields.warnings);
    let rows = prepared.rows();
    let skipped = merged(&unpacked.skipped, &meta.client_skipped);
    report.counts = Counts::of(&rows, skipped.len());
    report.title = Some(fields.title);
    report.images = cap(rows, &mut truncated.images);
    report.links_external = cap(
        converted.links_external.clone(),
        &mut truncated.links_external,
    );
    report.links_dropped = cap(
        converted.links_dropped.clone(),
        &mut truncated.links_dropped,
    );
    report.skipped = cap(skipped, &mut truncated.skipped);
    report.other_markdown = cap(
        unpacked
            .files
            .iter()
            .filter(|f| is_markdown(f) && f.as_str() != entry)
            .cloned()
            .collect(),
        &mut truncated.other_markdown,
    );
    report.raw_html_removed = converted.raw_html_removed;
    report.front = front_report(&converted.front, &mut truncated);
    report.gps = cap(prepared.gps.clone(), &mut truncated.gps);
    report.warnings = warnings;
    report.truncated = truncated;
    Ok(Analysis {
        report,
        front_slug: converted.front.slug.clone(),
    })
}

fn analyse_html(
    dir: &Path,
    meta: &Meta,
    entry: &str,
    mut report: Report,
    warnings: Vec<String>,
    mut truncated: Truncated,
) -> Result<Analysis, ServiceError> {
    let upload = meta.upload_path(dir);
    let check = staging::temp_dir_in(dir);
    let chosen = (meta.ext == "zip").then_some(entry);
    let bundle = html_posts::unpack_file(&meta.name, &upload, &check, chosen)?;
    let page = std::fs::read(check.join(&bundle.entry));
    staging::remove_dir(&check);
    let page = page.context("cannot read the entry page")?;

    let files: HashSet<&str> = bundle.files.iter().map(String::as_str).collect();
    let entry_dir = folder(&bundle.entry);
    let (mut missing, mut external) = (Vec::new(), Vec::new());
    let (mut seen_missing, mut seen_external) = (HashSet::new(), HashSet::new());
    for found in html_refs::scan(&page) {
        let value = found.value;
        if is_http(&value) || value.starts_with("//") {
            if found.tag != "a" && seen_external.insert(value.clone()) {
                external.push(value);
            }
            continue;
        }
        if value.starts_with('#') || has_scheme(&value) {
            continue;
        }
        let path = value.split(['?', '#']).next().unwrap_or("");
        if path.is_empty() {
            continue;
        }
        let mut path: String = percent_decode(path).nfc().collect();
        if path.ends_with('/') {
            path.push_str("index.html");
        }
        let present = normalize(entry_dir, &path).is_some_and(|p| files.contains(p.as_str()));
        if !present && seen_missing.insert(value.clone()) {
            missing.push(value);
        }
    }
    let title = bundle.title.clone().unwrap_or_else(|| stem(&meta.name));
    let skipped = merged(&bundle.skipped, &meta.client_skipped);
    report.counts = Counts {
        skipped: u32::try_from(skipped.len()).unwrap_or(u32::MAX),
        ..Counts::default()
    };
    report.entry = bundle.entry.clone();
    report.title = Some(title);
    report.skipped = cap(skipped, &mut truncated.skipped);
    report.html = Some(HtmlReport {
        title: bundle.title,
        missing_local: cap(missing, &mut truncated.missing_local),
        external: cap(external, &mut truncated.external),
    });
    report.warnings = warnings;
    report.truncated = truncated;
    Ok(Analysis {
        report,
        front_slug: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn entry_rules() {
        let pick = |list: &[&str]| choose_entry(&paths(list));
        assert_eq!(
            pick(&["index.html", "README.md"]),
            Some((Kind::Html, "index.html".into(), false))
        );
        assert_eq!(
            pick(&["Index.HTM", "a.md"]),
            Some((Kind::Html, "Index.HTM".into(), false))
        );
        assert_eq!(
            pick(&["a.md", "index.md", "README.md"]),
            Some((Kind::Markdown, "index.md".into(), false))
        );
        assert_eq!(
            pick(&["a.md", "readme.MD"]),
            Some((Kind::Markdown, "readme.MD".into(), false))
        );
        assert_eq!(
            pick(&["sub/only.markdown", "x.png"]),
            Some((Kind::Markdown, "sub/only.markdown".into(), false))
        );
        assert_eq!(
            pick(&["b/x.md", "a/y.md"]),
            Some((Kind::Markdown, "a/y.md".into(), true))
        );
        assert_eq!(
            pick(&["b.html", "a.html"]),
            Some((Kind::Html, "a.html".into(), true))
        );
        assert_eq!(
            pick(&["pages/a.html"]),
            Some((Kind::Html, "pages/a.html".into(), false))
        );
        assert_eq!(pick(&["a.txt", "b.png"]), None);
    }

    #[test]
    fn references_resolve_inside_the_folder_only() {
        let files = paths(&[
            "notes/post.md",
            "notes/img/a.png",
            "img/root.png",
            "Pics/B.PNG",
            "deep/x/photo.jpg",
            "photo.jpg",
            "two/A.png",
            "two/a.PNG",
        ]);
        let index = FileIndex::new(&files);
        let r = |src: &str| {
            resolve(
                &index,
                "notes",
                &ImageRef {
                    src,
                    alt: "",
                    title: None,
                    wikilink: false,
                },
            )
        };
        let local = |p: &str, case| Resolution::Local {
            path: p.into(),
            case,
        };
        assert_eq!(r("img/a.png"), local("notes/img/a.png", false));
        assert_eq!(r("./img/./a.png?x=1#frag"), local("notes/img/a.png", false));
        assert_eq!(r("<img/a.png>"), local("notes/img/a.png", false));
        assert_eq!(r("%69mg/a.png"), local("notes/img/a.png", false));
        assert_eq!(r("/img/root.png"), local("img/root.png", false));
        assert_eq!(r("../img/root.png"), local("img/root.png", false));
        assert_eq!(r("../pics/b.png"), local("Pics/B.PNG", true));
        assert_eq!(r("../../x.png"), Resolution::UnsupportedSource);
        assert_eq!(r("/../x.png"), Resolution::UnsupportedSource);
        assert_eq!(r("data:image/png;base64,x"), Resolution::UnsupportedSource);
        assert_eq!(r("file:///etc/x.png"), Resolution::UnsupportedSource);
        assert_eq!(r("//host/x.png"), Resolution::UnsupportedSource);
        assert_eq!(
            r("HTTPS://e.example/x.png"),
            Resolution::External("HTTPS://e.example/x.png".into())
        );
        // An http(s) URL the renderer would not keep (a control character,
        // no host) is unsupported, as the draft shows it as missing.
        assert_eq!(
            r("https://e.example/a\tb.png"),
            Resolution::UnsupportedSource
        );
        assert_eq!(r("https://"), Resolution::UnsupportedSource);
        assert_eq!(r("pic.svg"), Resolution::UnsupportedType);
        assert_eq!(r("pic"), Resolution::UnsupportedType);
        assert_eq!(
            r("gone.png"),
            Resolution::Missing {
                resolved: Some("notes/gone.png".into())
            }
        );
        // Two files equal but for case: no unique match.
        assert_eq!(
            r("../TWO/a.png"),
            Resolution::Missing {
                resolved: Some("TWO/a.png".into())
            }
        );
        assert_eq!(r(""), Resolution::Missing { resolved: None });

        let w = |src: &str| {
            resolve(
                &index,
                "notes",
                &ImageRef {
                    src,
                    alt: "",
                    title: None,
                    wikilink: true,
                },
            )
        };
        assert_eq!(w("photo.jpg"), local("photo.jpg", false));
        assert_eq!(w("x/photo.jpg"), local("deep/x/photo.jpg", false));
        assert_eq!(w("B.png"), local("Pics/B.PNG", true));
        assert_eq!(
            w("none.png"),
            Resolution::Missing {
                resolved: Some("none.png".into())
            }
        );
    }

    #[test]
    fn flat_uploads_match_folder_references_by_file_name() {
        // "Choose files" sends the picked files without their folders.
        let files = paths(&["post.md", "do.png", "Xanh.JPG"]);
        let index = FileIndex::new(&files);
        let r = |src: &str| {
            resolve(
                &index,
                "",
                &ImageRef {
                    src,
                    alt: "",
                    title: None,
                    wikilink: false,
                },
            )
        };
        assert_eq!(
            r("anh/do.png"),
            Resolution::Local {
                path: "do.png".into(),
                case: false
            }
        );
        assert_eq!(
            r("./anh/xanh.jpg"),
            Resolution::Local {
                path: "Xanh.JPG".into(),
                case: true
            }
        );
        assert_eq!(
            r("anh/gone.png"),
            Resolution::Missing {
                resolved: Some("anh/gone.png".into())
            }
        );
        // Leaving the upload is still refused.
        assert_eq!(r("../do.png"), Resolution::UnsupportedSource);

        // An upload with folders keeps the folder rules.
        let files = paths(&["post.md", "do.png", "img/x.png"]);
        let index = FileIndex::new(&files);
        let image = ImageRef {
            src: "anh/do.png",
            alt: "",
            title: None,
            wikilink: false,
        };
        assert_eq!(
            resolve(&index, "", &image),
            Resolution::Missing {
                resolved: Some("anh/do.png".into())
            }
        );
    }

    #[test]
    fn percent_decoding_is_done_once() {
        assert_eq!(percent_decode("a%20b%2541"), "a b%41");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        assert_eq!(percent_decode("%ff"), "%ff");
    }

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

    #[test]
    fn dates_are_read_in_the_site_time_zone() {
        let tz = jiff::tz::TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        let at = |s: &str| parse_date(s, &tz).map(|t| t.to_string());
        assert_eq!(at("2024-03-05").as_deref(), Some("2024-03-04T17:00:00Z"));
        assert_eq!(
            at("2024-03-05 08:30").as_deref(),
            Some("2024-03-05T01:30:00Z")
        );
        assert_eq!(
            at("2024-03-05T08:30:15").as_deref(),
            Some("2024-03-05T01:30:15Z")
        );
        assert_eq!(
            at("2024-03-05T08:30:00Z").as_deref(),
            Some("2024-03-05T08:30:00Z")
        );
        assert_eq!(
            at("2024-03-05T08:30:00+02:00").as_deref(),
            Some("2024-03-05T06:30:00Z")
        );
        assert_eq!(at("March 5"), None);
    }

    #[test]
    fn lists_are_capped_and_counted() {
        let mut dropped = 0;
        let list = cap((0..503).collect::<Vec<_>>(), &mut dropped);
        assert_eq!((list.len(), dropped), (500, 3));
        let mut dropped = 0;
        assert_eq!(cap(vec![1], &mut dropped).len(), 1);
        assert_eq!(dropped, 0);
    }
}
