//! Static HTML posts: an uploaded `.html` file or `.zip` bundle shown as a
//! post. Each upload is an immutable version stored in
//! `DATA_DIR/pages/<post_id>/v<n>/`; the post names its live version. The
//! rest of the life cycle (publish, schedule, trash, restore, purge, tags,
//! slug) is the one of `services::posts`.

use std::path::{Path, PathBuf};

use anyhow::Context;
use bytes::Bytes;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;
use tokio::sync::SemaphorePermit;

use crate::db::Db;
use crate::repo;
use crate::repo::html_pages::{NewVersion, VersionRow};
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::posts::{self, MAX_TITLE_CHARS, Post};
use crate::services::search::fold_d;
use crate::services::users::User;
use crate::services::{ClearPages, ServiceError, staging};
use fp_theme::archive::{self, Limits};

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

/// The name a single uploaded page is stored under.
const SINGLE_ENTRY: &str = "index.html";

/// Most characters of entry text kept for search.
const MAX_TEXT_CHARS: usize = 100_000;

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

/// How an HTML post is shown on the public site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayMode {
    /// In a frame inside the theme's post page.
    Embedded,
    /// A bare page with the frame filling the window.
    Fullscreen,
}

impl DisplayMode {
    /// The stored value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Embedded => "embedded",
            Self::Fullscreen => "fullscreen",
        }
    }

    /// Parse a stored or submitted value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "embedded" => Some(Self::Embedded),
            "fullscreen" => Some(Self::Fullscreen),
            _ => None,
        }
    }
}

/// A checked upload, written to its staging folder.
#[derive(Debug)]
pub struct Bundle {
    /// Path of the entry page among `files`.
    pub entry: String,
    /// Paths of the files stored (allowed extensions only).
    pub files: Vec<String>,
    /// Bytes stored.
    pub size_bytes: u64,
    /// Paths not stored because of their type, sorted.
    pub skipped: Vec<String>,
    /// The first `<title>` of the entry page, decoded and trimmed.
    pub title: Option<String>,
    /// Visible text of the entry page, for search.
    pub text: String,
}

/// One stored version of an HTML post.
#[derive(Clone, Debug, serde::Serialize)]
pub struct HtmlVersion {
    pub id: i64,
    pub post_id: i64,
    pub version: i64,
    /// Path of the entry page inside the version folder.
    pub entry: String,
    pub file_count: i64,
    pub size_bytes: i64,
    /// SHA-256 of the upload, lowercase hex.
    pub sha256: String,
    /// Paths of the upload that were not stored.
    pub skipped: Vec<String>,
    /// Words of the entry page's visible text.
    pub word_count: i64,
    /// The start of that text, at most [`EXCERPT_CHARS`] characters.
    pub excerpt: String,
    pub created_at: String,
    pub created_by: Option<i64>,
    /// Whether it is the post's live version.
    pub current: bool,
}

impl HtmlVersion {
    fn from_row(row: VersionRow, current_id: Option<i64>) -> Self {
        let skipped = serde_json::from_str(&row.skipped).unwrap_or_else(|error| {
            tracing::warn!(version_id = row.id, %error, "stored skipped list is not valid JSON");
            Vec::new()
        });
        Self {
            current: current_id == Some(row.id),
            id: row.id,
            post_id: row.post_id,
            version: row.version,
            entry: row.entry_file,
            file_count: row.file_count,
            size_bytes: row.size_bytes,
            sha256: row.sha256,
            skipped,
            word_count: row.word_count,
            excerpt: row.excerpt,
            created_at: row.created_at,
            created_by: row.created_by,
        }
    }
}

/// What the public site needs to show an HTML post: which file of which
/// version to frame, and how.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct HtmlView {
    pub post_id: i64,
    pub version: i64,
    /// Path of the entry page inside the version folder.
    pub entry: String,
    pub mode: DisplayMode,
}

impl HtmlView {
    /// The view of `post` at its current version, read from the version
    /// row `row`. An unknown stored mode shows the post embedded.
    pub(crate) fn new(post: &Post, row: &VersionRow) -> Self {
        Self {
            post_id: post.id,
            version: row.version,
            entry: row.entry_file.clone(),
            mode: DisplayMode::parse(&post.display_mode).unwrap_or(DisplayMode::Embedded),
        }
    }
}

/// The start of `text` for lists and feeds: at most `max` characters, cut
/// after the last whole word that fits (a single longer word is cut).
pub fn excerpt(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut chars = 0;
    for word in text.split_whitespace() {
        let len = word.chars().count();
        let sep = usize::from(chars > 0);
        if chars + sep + len > max {
            if chars == 0 {
                out = word.chars().take(max).collect();
            }
            break;
        }
        if sep == 1 {
            out.push(' ');
        }
        out.push_str(word);
        chars += sep + len;
    }
    out
}

/// The number of words in `text` (runs of non-space characters).
fn word_count(text: &str) -> i64 {
    i64::try_from(text.split_whitespace().count()).unwrap_or(i64::MAX)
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

/// The file name of an upload, without any folder a browser may send.
fn base_name(upload_name: &str) -> &str {
    upload_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(upload_name)
        .trim()
}

/// The lower-case extension of a path (`""` when it has none).
fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn is_html(path: &str) -> bool {
    matches!(extension(path).as_str(), "html" | "htm")
}

/// Check an upload and write the files it keeps to `dir` (created here): a
/// single `.html`/`.htm` file (stored as `index.html`) or a `.zip` bundle
/// (unpacked safely one file at a time, straight to disk; files of other
/// types skipped). The entry page is `entry` when given (it must be one of
/// the stored `.html`/`.htm` files), else `index.html` (or `index.htm`) at
/// the root, else the only `.html`/`.htm` file at the root; it is the only
/// file read back into memory. Every HTML file is at most
/// [`HTML_FILE_MAX`]. Refusals are `ServiceError::Refused` with an admin
/// catalog key (`error.html_*`, `error.zip_*`). On any error `dir` is
/// removed.
pub fn unpack(
    upload_name: &str,
    bytes: &[u8],
    dir: &Path,
    entry: Option<&str>,
) -> Result<Bundle, ServiceError> {
    unpack_from(
        upload_name,
        std::io::Cursor::new(bytes),
        bytes.len() as u64,
        dir,
        entry,
    )
    .inspect_err(|_| staging::remove_dir(dir))
}

/// [`unpack`] reading the upload from the file at `path` (a zip is read
/// through the file, never whole into memory).
pub fn unpack_file(
    upload_name: &str,
    path: &Path,
    dir: &Path,
    entry: Option<&str>,
) -> Result<Bundle, ServiceError> {
    let result = (|| {
        let file =
            std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let len = file
            .metadata()
            .with_context(|| format!("cannot read {}", path.display()))?
            .len();
        unpack_from(upload_name, std::io::BufReader::new(file), len, dir, entry)
    })();
    result.inspect_err(|_| staging::remove_dir(dir))
}

fn unpack_from<R: std::io::Read + std::io::Seek>(
    upload_name: &str,
    mut source: R,
    len: u64,
    dir: &Path,
    entry: Option<&str>,
) -> Result<Bundle, ServiceError> {
    let name = base_name(upload_name);
    let (files, skipped, size_bytes) = match extension(name).as_str() {
        "html" | "htm" => {
            if len > HTML_FILE_MAX as u64 {
                return Err(refused("error.html_file_too_large"));
            }
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(
                &mut std::io::Read::take(&mut source, HTML_FILE_MAX as u64 + 1),
                &mut bytes,
            )
            .context("cannot read the upload")?;
            if bytes.len() > HTML_FILE_MAX {
                return Err(refused("error.html_file_too_large"));
            }
            let size_bytes = staging::write_files(dir, [(SINGLE_ENTRY, &bytes[..])])?;
            (vec![SINGLE_ENTRY.to_string()], Vec::new(), size_bytes)
        }
        "zip" => {
            if len > HTML_ZIP_MAX as u64 {
                return Err(refused("error.html_too_large"));
            }
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
            let (mut files, mut skipped, mut size_bytes) = (Vec::new(), Vec::new(), 0);
            // Skipped types are listed, not inflated: their size or ratio
            // never refuses the bundle.
            let keep = |path: &str| {
                let kept = ALLOWED_EXTENSIONS.contains(&extension(path).as_str());
                if !kept {
                    skipped.push(path.to_string());
                }
                kept
            };
            archive::visit_zip_kept(source, &HTML_ZIP_LIMITS, keep, |path, reader| {
                let html = is_html(path);
                let cap = if html {
                    HTML_FILE_MAX as u64 + 1
                } else {
                    u64::MAX
                };
                let written = write_entry(dir, path, &mut std::io::Read::take(reader, cap))?;
                if html && written > HTML_FILE_MAX as u64 {
                    return Err(ServiceError::Refused {
                        key: "error.html_entry_too_large",
                        detail: Some(path.to_string()),
                    });
                }
                size_bytes += written;
                files.push(path.to_string());
                Ok(())
            })?;
            skipped.sort();
            (files, skipped, size_bytes)
        }
        _ => return Err(refused("error.html_type")),
    };
    let entry = match entry {
        Some(chosen) if is_html(chosen) && files.iter().any(|f| f == chosen) => chosen.to_string(),
        Some(_) => return Err(refused("error.html_no_entry")),
        None => find_entry(&files).ok_or_else(|| refused("error.html_no_entry"))?,
    };
    let page_path = dir.join(&entry);
    let page = std::fs::read(&page_path)
        .with_context(|| format!("cannot read {}", page_path.display()))?;
    let PageText { title, text } = page_text(&page);
    Ok(Bundle {
        entry,
        files,
        size_bytes,
        skipped,
        title,
        text,
    })
}

/// Write one file of a bundle at `path` (checked by `archive`: relative,
/// no `..`) under `dir`. Returns the bytes written.
fn write_entry(dir: &Path, path: &str, reader: &mut impl std::io::Read) -> anyhow::Result<u64> {
    let target = dir.join(path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let mut file = std::fs::File::create(&target)
        .with_context(|| format!("cannot write {}", target.display()))?;
    std::io::copy(reader, &mut file).with_context(|| format!("cannot write {}", target.display()))
}

/// The entry page among the stored files of a bundle.
fn find_entry(files: &[String]) -> Option<String> {
    let root: Vec<&str> = files
        .iter()
        .map(String::as_str)
        .filter(|p| !p.contains('/'))
        .collect();
    for index in ["index.html", "index.htm"] {
        if let Some(found) = root.iter().find(|p| **p == index) {
            return Some(found.to_string());
        }
    }
    for index in ["index.html", "index.htm"] {
        if let Some(found) = root.iter().find(|p| p.eq_ignore_ascii_case(index)) {
            return Some(found.to_string());
        }
    }
    let mut pages = root.iter().filter(|p| is_html(p));
    match (pages.next(), pages.next()) {
        (Some(only), None) => Some(only.to_string()),
        _ => None,
    }
}

/// What search and the default title take from a page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageText {
    /// The first `<title>`: entities decoded, white space collapsed, at
    /// most 200 characters; `None` when missing or blank.
    pub title: Option<String>,
    /// The visible text: no tags, comments, scripts, styles, `<noscript>`
    /// or `<template>`; entities decoded; white space collapsed; at most
    /// 100 000 characters.
    pub text: String,
}

/// Elements whose content is not visible text (or, for `title`, is read
/// on its own). Their content is skipped up to the matching end tag.
const RAW_TEXT: &[&str] = &["script", "style", "noscript", "template", "title"];

/// Elements that sit inside a word's flow; others separate words.
const INLINE: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "cite", "code", "data", "dfn", "em", "font", "i", "kbd",
    "mark", "q", "s", "samp", "small", "span", "strong", "sub", "sup", "time", "u", "var", "wbr",
];

/// Read the title and the visible text of an HTML page. A small scanner,
/// not a full HTML parser: it only has to find text for search and a
/// default title, never to decide what is safe.
pub fn page_text(html: &[u8]) -> PageText {
    let html = String::from_utf8_lossy(html);
    let html = html.as_ref();
    let bytes = html.as_bytes();
    // Same byte offsets as `html`: ASCII lower-casing keeps lengths.
    let lower = html.to_ascii_lowercase();
    let mut title = None;
    let mut raw = String::new();
    let mut text_start = 0;
    let mut i = 0;
    // Raw text grows by at most the page; stop well past the limit.
    let budget = MAX_TEXT_CHARS * 8;
    while i < bytes.len() && raw.len() < budget {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if lower[i..].starts_with("<!--") {
            raw.push_str(&html[text_start..i]);
            i = lower[i + 4..]
                .find("-->")
                .map_or(bytes.len(), |p| i + 4 + p + 3);
            text_start = i;
            continue;
        }
        let closing = bytes.get(i + 1) == Some(&b'/');
        let name_at = i + 1 + usize::from(closing);
        if !bytes
            .get(name_at)
            .is_some_and(|c| c.is_ascii_alphabetic() || (!closing && matches!(c, b'!' | b'?')))
        {
            // A `<` that starts no tag is text.
            i += 1;
            continue;
        }
        raw.push_str(&html[text_start..i]);
        let end = tag_end(bytes, i);
        let name = tag_name(&lower[name_at..end]);
        i = end;
        if !closing && RAW_TEXT.contains(&name) {
            let close = format!("</{name}");
            let content_end = lower[i..].find(&close).map_or(bytes.len(), |p| i + p);
            if name == "title" && title.is_none() {
                title =
                    Some(clean(&html[i..content_end], MAX_TITLE_CHARS)).filter(|t| !t.is_empty());
            }
            i = if content_end < bytes.len() {
                tag_end(bytes, content_end)
            } else {
                content_end
            };
            raw.push(' ');
        } else if !INLINE.contains(&name) {
            raw.push(' ');
        }
        text_start = i;
    }
    if raw.len() < budget {
        raw.push_str(&html[text_start.min(bytes.len())..]);
    }
    PageText {
        title,
        text: clean(&raw, MAX_TEXT_CHARS),
    }
}

/// The offset just past the `>` closing the tag that starts at `start`
/// (the end of the input when there is none). Quotes count only around
/// attribute values (after `=`), so a stray apostrophe ends nothing.
fn tag_end(bytes: &[u8], start: usize) -> usize {
    let mut quote: Option<u8> = None;
    let mut after_equals = false;
    for (j, &b) in bytes.iter().enumerate().skip(start + 1) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'>' => return j + 1,
                b'"' | b'\'' if after_equals => quote = Some(b),
                b'=' => after_equals = true,
                b if b.is_ascii_whitespace() => {}
                _ => after_equals = false,
            },
        }
    }
    bytes.len()
}

/// The (lower-case) name at the start of a tag's text.
fn tag_name(tag: &str) -> &str {
    let end = tag
        .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
        .unwrap_or(tag.len());
    &tag[..end]
}

/// Decode entities, collapse white space, trim, keep at most `max` chars.
fn clean(raw: &str, max: usize) -> String {
    let decoded = decode_entities(raw);
    let mut out = String::new();
    let mut chars = 0;
    for word in decoded.split_whitespace() {
        if chars > 0 {
            out.push(' ');
            chars += 1;
        }
        out.push_str(word);
        chars += word.chars().count();
        if chars >= max {
            break;
        }
    }
    match out.char_indices().nth(max) {
        Some((cut, _)) => out[..cut].trim_end().to_string(),
        None => out,
    }
}

/// Decode `&amp; &lt; &gt; &quot; &apos; &nbsp;` and numeric references;
/// anything else is left as written.
fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match entity(rest) {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The character of the reference at the start of `s` (which starts with
/// `&`) and its length including the `;`.
fn entity(s: &str) -> Option<(char, usize)> {
    let semi = s.bytes().take(12).position(|b| b == b';')?;
    let name = &s[1..semi];
    let c = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code).filter(|c| *c != '\0')?
        }
    };
    Some((c, semi + 1))
}

/// A bundle written to a temporary folder in `pages/`, ready to be moved.
struct Staged {
    tmp: PathBuf,
    entry: String,
    size_bytes: u64,
    file_count: u64,
    sha256: String,
    skipped: Vec<String>,
    title: Option<String>,
    text: String,
    word_count: i64,
    excerpt: String,
}

/// Where an upload's bytes are.
enum Source {
    /// In memory (tests and callers holding the bytes).
    Bytes(Bytes),
    /// In a file (an upload streamed to disk, or an import session's).
    File(PathBuf),
}

/// Check the upload and write its files to `pages/.tmp-<random>/`, off
/// the async threads. Nothing is left on disk when the check fails.
///
/// `permit` (the heavy upload slot) moves into the blocking work and comes
/// back with its result: when the caller's future is dropped mid-way (the
/// client went away), the slot stays taken until the unpacking ends.
async fn stage(
    pages_dir: &Path,
    upload_name: &str,
    source: Source,
    entry: Option<&str>,
    permit: SemaphorePermit<'static>,
) -> Result<(Staged, SemaphorePermit<'static>), ServiceError> {
    let (pages_dir, name) = (pages_dir.to_path_buf(), upload_name.to_string());
    let entry = entry.map(str::to_string);
    let (staged, permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let staged = stage_blocking(&pages_dir, &name, &source, entry.as_deref());
        (staged, permit)
    })
    .await
    .map_err(internal)?;
    Ok((staged?, permit))
}

fn stage_blocking(
    pages_dir: &Path,
    name: &str,
    source: &Source,
    entry: Option<&str>,
) -> Result<Staged, ServiceError> {
    let tmp = staging::temp_dir_in(pages_dir);
    let (bundle, sha256) = match source {
        Source::Bytes(bytes) => (
            unpack(name, bytes, &tmp, entry)?,
            hex(&Sha256::digest(bytes)),
        ),
        Source::File(path) => {
            let bundle = unpack_file(name, path, &tmp, entry)?;
            match file_sha256(path) {
                Ok(sha256) => (bundle, sha256),
                Err(err) => {
                    staging::remove_dir(&tmp);
                    return Err(err.into());
                }
            }
        }
    };
    Ok(Staged {
        tmp,
        entry: bundle.entry,
        size_bytes: bundle.size_bytes,
        file_count: bundle.files.len() as u64,
        sha256,
        skipped: bundle.skipped,
        title: bundle.title,
        word_count: word_count(&bundle.text),
        excerpt: excerpt(&bundle.text, EXCERPT_CHARS),
        text: bundle.text,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of a file's bytes (lowercase hex), read in chunks.
fn file_sha256(path: &Path) -> anyhow::Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf)
            .with_context(|| format!("cannot read {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Record the staged files as the next version of `post` and make it
/// current, moving the files into place, inside `tx` (not committed).
/// Returns the version number and the folder it was moved to.
async fn add_staged(
    tx: &mut SqliteConnection,
    pages_dir: &Path,
    actor: &User,
    post_id: i64,
    staged: &Staged,
) -> Result<(i64, PathBuf), ServiceError> {
    let version = repo::html_pages::next_version(&mut *tx, post_id).await?;
    let skipped = serde_json::to_string(&staged.skipped).map_err(anyhow::Error::from)?;
    let version_id = repo::html_pages::insert(
        &mut *tx,
        &NewVersion {
            post_id,
            version,
            entry_file: &staged.entry,
            file_count: i64::try_from(staged.file_count).unwrap_or(i64::MAX),
            size_bytes: i64::try_from(staged.size_bytes).unwrap_or(i64::MAX),
            sha256: &staged.sha256,
            skipped: &skipped,
            word_count: staged.word_count,
            excerpt: &staged.excerpt,
            created_by: Some(actor.id),
        },
    )
    .await?;
    repo::posts::set_current_html_version(&mut *tx, post_id, version_id).await?;
    // The row did not exist, so a folder already there is left over from an
    // interrupted upload: it is replaced.
    let target = version_dir(pages_dir, post_id, version);
    let (tmp, to) = (staged.tmp.clone(), target.clone());
    tokio::task::spawn_blocking(move || staging::move_into_place(&tmp, &to))
        .await
        .map_err(internal)??;
    Ok((version, target))
}

/// Commit `tx`; on failure the files moved to `written` are removed.
async fn commit(
    tx: sqlx::Transaction<'_, sqlx::Sqlite>,
    written: &Path,
) -> Result<(), ServiceError> {
    if let Err(err) = tx.commit().await {
        staging::remove_dir(written);
        return Err(anyhow::Error::from(err).into());
    }
    Ok(())
}

/// Put the post into the search index with the text of its live page.
async fn index(tx: &mut SqliteConnection, post: &Post, text: &str) -> Result<(), ServiceError> {
    repo::posts::index(
        &mut *tx,
        post.id,
        &fold_d(&post.title),
        &fold_d(&post.summary),
        &fold_d(text),
    )
    .await?;
    Ok(())
}

/// The default title of an upload without a `<title>`: its file name
/// without the extension, at most 200 characters.
fn title_from_name(upload_name: &str) -> String {
    let name = base_name(upload_name);
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    stem.trim().chars().take(MAX_TITLE_CHARS).collect()
}

/// Create a draft HTML post from an upload, with the upload as version 1.
/// The title is the page's `<title>`, else the file name; the slug comes
/// from the title like a text post's. Returns the post ID.
///
/// `permit` is the heavy upload slot ([`staging::upload_permit`]), held
/// until the post is stored and moved into the unpacking work.
pub async fn create(
    parts: &HtmlParts<'_>,
    actor: &User,
    upload_name: &str,
    bytes: Bytes,
    permit: SemaphorePermit<'static>,
) -> Result<i64, ServiceError> {
    create_from(
        parts,
        actor,
        upload_name,
        Source::Bytes(bytes),
        None,
        None,
        permit,
    )
    .await
    .map(|(id, _permit)| id)
}

/// [`create`] from an upload stored in the file at `path` (an import
/// session's), with the entry page `entry` when given (any stored
/// `.html`/`.htm` of the bundle; else the automatic rule). `import`, when
/// given, is added to the `post.created` audit detail under `import`.
/// The upload slot `permit` comes back with the post ID, so the caller
/// can hold it until its own bookkeeping is done.
pub async fn create_from_path(
    parts: &HtmlParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    upload_name: &str,
    path: &Path,
    entry: Option<&str>,
    import: Option<serde_json::Value>,
) -> Result<(i64, SemaphorePermit<'static>), ServiceError> {
    create_from(
        parts,
        actor,
        upload_name,
        Source::File(path.to_path_buf()),
        entry,
        import,
        permit,
    )
    .await
}

async fn create_from(
    parts: &HtmlParts<'_>,
    actor: &User,
    upload_name: &str,
    source: Source,
    entry: Option<&str>,
    import: Option<serde_json::Value>,
    permit: SemaphorePermit<'static>,
) -> Result<(i64, SemaphorePermit<'static>), ServiceError> {
    // Refused before anything is unpacked.
    access::require(actor, Perm::HtmlPostUpload)?;
    let (staged, permit) = stage(&parts.pages_dir, upload_name, source, entry, permit).await?;
    let result = create_staged(parts, actor, upload_name, &staged, import).await;
    if result.is_err() {
        staging::remove_dir(&staged.tmp);
    }
    result.map(|id| (id, permit))
}

async fn create_staged(
    parts: &HtmlParts<'_>,
    actor: &User,
    upload_name: &str,
    staged: &Staged,
    import: Option<serde_json::Value>,
) -> Result<i64, ServiceError> {
    let title = staged
        .title
        .clone()
        .unwrap_or_else(|| title_from_name(upload_name));
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let id = repo::posts::insert_html(&mut *tx, actor.id).await?;
    let slug = posts::derive_slug(&mut tx, &title, id).await?;
    repo::posts::set_meta(&mut *tx, id, &title, "", slug.as_deref()).await?;
    let post = editable_html_post(&mut tx, actor, id).await?;
    index(&mut tx, &post, &staged.text).await?;
    let (version, _) = add_staged(&mut tx, &parts.pages_dir, actor, id, staged).await?;
    // From here a failure leaves no post, so its whole folder goes.
    let dir = post_dir(&parts.pages_dir, id);
    let mut detail = json!({ "kind": "html", "version": version, "sha256": staged.sha256 });
    if let Some(import) = import {
        detail["import"] = import;
    }
    let audit = posts::audit(&mut tx, Some(actor.id), "post.created", id, detail).await;
    if let Err(err) = audit {
        staging::remove_dir(&dir);
        return Err(err);
    }
    commit(tx, &dir).await?;
    Ok(id)
}

/// Add an upload as the next version of an HTML post and make it current.
/// The post's title, slug and summary stay; its search text is the new
/// page's. A trashed post is `Conflict("in_trash")`. `permit` is the heavy
/// upload slot, as for [`create`].
pub async fn add_version(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    upload_name: &str,
    bytes: Bytes,
    permit: SemaphorePermit<'static>,
) -> Result<(), ServiceError> {
    let source = Source::Bytes(bytes);
    add_version_from(parts, actor, post_id, upload_name, source, permit).await
}

/// [`add_version`] from an upload stored in the file at `path` (the upload
/// routes stream it there, so a 100 MiB bundle is never held in memory).
pub async fn add_version_from_path(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    upload_name: &str,
    path: &Path,
    permit: SemaphorePermit<'static>,
) -> Result<(), ServiceError> {
    let source = Source::File(path.to_path_buf());
    add_version_from(parts, actor, post_id, upload_name, source, permit).await
}

async fn add_version_from(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    upload_name: &str,
    source: Source,
    permit: SemaphorePermit<'static>,
) -> Result<(), ServiceError> {
    // Checked first so a refused post costs no unpacking; checked again
    // inside the transaction.
    access::require(actor, Perm::HtmlPostUpload)?;
    editable(actor, repo::posts::find(&parts.db.read, post_id).await?)?;
    let (staged, _permit) = stage(&parts.pages_dir, upload_name, source, None, permit).await?;
    let result = add_version_staged(parts, actor, post_id, &staged).await;
    if result.is_err() {
        staging::remove_dir(&staged.tmp);
    }
    result?;
    parts.pages.clear_pages();
    Ok(())
}

async fn add_version_staged(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    staged: &Staged,
) -> Result<(), ServiceError> {
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    access::require(actor, Perm::HtmlPostUpload)?;
    let post = editable_html_post(&mut tx, actor, post_id).await?;
    index(&mut tx, &post, &staged.text).await?;
    let (version, target) = add_staged(&mut tx, &parts.pages_dir, actor, post_id, staged).await?;
    let audit = posts::audit(
        &mut tx,
        Some(actor.id),
        "post.html_version_added",
        post_id,
        json!({ "version": version, "sha256": staged.sha256 }),
    )
    .await;
    if let Err(err) = audit {
        staging::remove_dir(&target);
        return Err(err);
    }
    commit(tx, &target).await
}

/// Make an older version current again. No version is deleted; the search
/// text becomes that version's page text. The current version itself is
/// `Conflict("already_current")`; an unknown one `NotFound`.
pub async fn rollback(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    version: i64,
) -> Result<(), ServiceError> {
    // A post `actor` may not edit is refused before its files are read.
    editable(actor, repo::posts::find(&parts.db.read, post_id).await?)?;
    let row = repo::html_pages::find(&parts.db.read, post_id, version)
        .await?
        .ok_or(ServiceError::NotFound)?;
    let entry = version_dir(&parts.pages_dir, post_id, version).join(&row.entry_file);
    let page = tokio::fs::read(&entry)
        .await
        .with_context(|| format!("cannot read {}", entry.display()))?;
    let text = tokio::task::spawn_blocking(move || page_text(&page).text)
        .await
        .map_err(internal)?;

    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_html_post(&mut tx, actor, post_id).await?;
    let row = repo::html_pages::find(&mut *tx, post_id, version)
        .await?
        .ok_or(ServiceError::NotFound)?;
    if post.current_html_version_id == Some(row.id) {
        return Err(ServiceError::Conflict("already_current"));
    }
    let previous = match post.current_html_version_id {
        Some(id) => repo::html_pages::find_by_id(&mut *tx, id)
            .await?
            .map(|v| v.version),
        None => None,
    };
    repo::posts::set_current_html_version(&mut *tx, post_id, row.id).await?;
    index(&mut tx, &post, &text).await?;
    posts::audit(
        &mut tx,
        Some(actor.id),
        "post.html_rolled_back",
        post_id,
        json!({ "version": version, "previous": previous }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    Ok(())
}

/// Every version of an HTML post, newest first. `NotFound` for a text
/// post, a missing one or one `actor` may not see; a trashed post still
/// lists its versions.
pub async fn versions(
    db: &Db,
    actor: &User,
    post_id: i64,
) -> Result<Vec<HtmlVersion>, ServiceError> {
    let post = repo::posts::find(&db.read, post_id)
        .await?
        .filter(|p| p.kind == "html")
        .ok_or(ServiceError::NotFound)?;
    posts::check_visible(actor, &post)?;
    Ok(repo::html_pages::list(&db.read, post_id)
        .await?
        .into_iter()
        .map(|row| HtmlVersion::from_row(row, post.current_html_version_id))
        .collect())
}

/// Version `version` of HTML post `post_id`, whatever the post's status
/// (for signed previews: the signed link is the permission, so no user is
/// checked). `None` when either does not exist.
pub async fn find_version(
    db: &Db,
    post_id: i64,
    version: i64,
) -> Result<Option<HtmlVersion>, ServiceError> {
    let Some(post) = repo::posts::find(&db.read, post_id)
        .await?
        .filter(|p| p.kind == "html")
    else {
        return Ok(None);
    };
    Ok(repo::html_pages::find(&db.read, post_id, version)
        .await?
        .map(|row| HtmlVersion::from_row(row, post.current_html_version_id)))
}

/// Version `version` of post `post_id` when the public may read it: the
/// post is a published HTML post, not in the trash, and this is its
/// current version. `None` otherwise.
pub async fn public_version(
    db: &Db,
    post_id: i64,
    version: i64,
) -> Result<Option<HtmlVersion>, ServiceError> {
    let Some(post) = repo::posts::find(&db.read, post_id).await? else {
        return Ok(None);
    };
    if post.kind != "html" || post.status != "published" || post.deleted_at.is_some() {
        return Ok(None);
    }
    Ok(repo::html_pages::find(&db.read, post_id, version)
        .await?
        .filter(|row| post.current_html_version_id == Some(row.id))
        .map(|row| HtmlVersion::from_row(row, post.current_html_version_id)))
}

/// Choose how an HTML post is shown.
pub async fn set_display_mode(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    mode: DisplayMode,
) -> Result<(), ServiceError> {
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_html_post(&mut tx, actor, post_id).await?;
    if post.display_mode == mode.as_str() {
        return Ok(());
    }
    repo::posts::set_display_mode(&mut *tx, post_id, mode.as_str()).await?;
    posts::audit(
        &mut tx,
        Some(actor.id),
        "post.display_mode_changed",
        post_id,
        json!({ "mode": mode.as_str() }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    Ok(())
}

/// The details of an HTML post as the admin sends them.
#[derive(Clone, Debug)]
pub struct HtmlMeta<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    /// A slug typed by the admin; `None` keeps the current one (or derives
    /// one from the title while there is none).
    pub slug: Option<&'a str>,
    pub tags: &'a [&'a str],
    pub mode: DisplayMode,
}

/// Save the title, summary, slug, tags and display mode of an HTML post,
/// checked exactly as a text post's save checks them. The search index
/// gets the new title and summary and keeps the page text. Audited as
/// `post.meta_saved`, plus `post.display_mode_changed` when the mode
/// changes. A trashed post is `Conflict("in_trash")`.
pub async fn save_meta(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    meta: &HtmlMeta<'_>,
) -> Result<(), ServiceError> {
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_html_post(&mut tx, actor, post_id).await?;
    let checked = posts::check_meta(
        &mut tx,
        &post,
        &posts::Meta {
            title: meta.title,
            summary: meta.summary,
            slug: meta.slug,
            tags: Some(meta.tags),
        },
    )
    .await?;
    posts::write_meta(&mut tx, post_id, &checked).await?;
    repo::posts::reindex_meta(
        &mut *tx,
        post_id,
        &fold_d(&checked.title),
        &fold_d(&checked.summary),
    )
    .await?;
    posts::audit(
        &mut tx,
        Some(actor.id),
        "post.meta_saved",
        post_id,
        json!({ "slug": checked.slug }),
    )
    .await?;
    if post.display_mode != meta.mode.as_str() {
        repo::posts::set_display_mode(&mut *tx, post_id, meta.mode.as_str()).await?;
        posts::audit(
            &mut tx,
            Some(actor.id),
            "post.display_mode_changed",
            post_id,
            json!({ "mode": meta.mode.as_str() }),
        )
        .await?;
    }
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    Ok(())
}

/// What the admin page of an HTML post shows.
#[derive(Clone, Debug)]
pub struct HtmlPost {
    pub post: Post,
    pub tags: Vec<posts::Tag>,
    /// Newest first.
    pub versions: Vec<HtmlVersion>,
}

/// An HTML post with its tags and versions, in the trash or not.
/// `NotFound` for a text post, a missing one or one `actor` may not see.
pub async fn get(db: &Db, actor: &User, post_id: i64) -> Result<HtmlPost, ServiceError> {
    let post = repo::posts::find(&db.read, post_id)
        .await?
        .filter(|p| p.kind == "html")
        .ok_or(ServiceError::NotFound)?;
    posts::check_visible(actor, &post)?;
    let tags = repo::tags::for_post(&db.read, post_id).await?;
    let versions = repo::html_pages::list(&db.read, post_id)
        .await?
        .into_iter()
        .map(|row| HtmlVersion::from_row(row, post.current_html_version_id))
        .collect();
    Ok(HtmlPost {
        post,
        tags,
        versions,
    })
}

/// `post` if it is an HTML post `actor` may edit, not in the trash:
/// `NotFound` for a text post, a missing one or one `actor` may not edit,
/// `Conflict("in_trash")` for a trashed one.
fn editable(actor: &User, post: Option<Post>) -> Result<Post, ServiceError> {
    let post = post
        .filter(|p| p.kind == "html")
        .ok_or(ServiceError::NotFound)?;
    posts::check(actor, &post, Perm::PostEditOwn, Perm::PostEditAny)?;
    if post.deleted_at.is_some() {
        return Err(ServiceError::Conflict("in_trash"));
    }
    Ok(post)
}

/// The HTML post `id` if it is not in the trash, see [`editable`].
async fn editable_html_post(
    tx: &mut SqliteConnection,
    actor: &User,
    id: i64,
) -> Result<Post, ServiceError> {
    editable(actor, repo::posts::find(&mut *tx, id).await?)
}

/// Remove the files of a purged HTML post (after its rows are gone), off
/// the async threads.
pub(crate) async fn remove_files(pages_dir: &Path, post_id: i64) {
    let dir = post_dir(pages_dir, post_id);
    if let Err(err) = tokio::task::spawn_blocking(move || staging::remove_dir(&dir)).await {
        tracing::warn!(post_id, error = %err, "cannot remove the files of a purged post");
    }
}

/// Remove the folders of versions `versions` of post `post_id` (after
/// their rows are gone), off the async threads.
pub(crate) async fn remove_version_files(pages_dir: &Path, post_id: i64, versions: Vec<i64>) {
    if versions.is_empty() {
        return;
    }
    let dirs: Vec<PathBuf> = versions
        .into_iter()
        .map(|v| version_dir(pages_dir, post_id, v))
        .collect();
    let removed = tokio::task::spawn_blocking(move || {
        for dir in &dirs {
            staging::remove_dir(dir);
        }
    })
    .await;
    if let Err(err) = removed {
        tracing::warn!(post_id, error = %err, "cannot remove the folders of old versions");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// Unpack into a fresh folder that is dropped with the test.
    fn check_bundle(name: &str, bytes: &[u8]) -> Result<Bundle, ServiceError> {
        let root = tempfile::tempdir().unwrap();
        unpack(name, bytes, &root.path().join("v"), None)
    }

    fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn key(result: Result<Bundle, ServiceError>) -> &'static str {
        match result {
            Err(ServiceError::Refused { key, .. }) => key,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn paths(bundle: &Bundle) -> Vec<&str> {
        let mut p: Vec<&str> = bundle.files.iter().map(String::as_str).collect();
        p.sort();
        p
    }

    #[test]
    fn a_single_page_is_stored_as_index_html() {
        for name in ["Page.HTML", "dir/page.htm", r"C:\x\page.html"] {
            let bundle = check_bundle(name, b"<title>Hi</title><p>body</p>").unwrap();
            assert_eq!(bundle.entry, "index.html", "{name}");
            assert_eq!(paths(&bundle), ["index.html"]);
            assert_eq!(bundle.title.as_deref(), Some("Hi"));
            assert_eq!(bundle.text, "body");
            assert!(bundle.skipped.is_empty());
        }
    }

    #[test]
    fn other_types_are_refused() {
        for name in ["a.pdf", "a", "html", ".html", "a.html.txt", "a.zip.exe"] {
            assert_eq!(key(check_bundle(name, b"x")), "error.html_type", "{name}");
        }
    }

    #[test]
    fn index_html_at_the_root_is_the_entry() {
        let zip = zip_of(&[
            ("index.html", b"<p>i</p>"),
            ("other.html", b"<p>o</p>"),
            ("css/site.css", b"p{}"),
        ]);
        let bundle = check_bundle("b.zip", &zip).unwrap();
        assert_eq!(bundle.entry, "index.html");
        assert_eq!(paths(&bundle), ["css/site.css", "index.html", "other.html"]);
        assert_eq!(bundle.text, "i");

        let zip = zip_of(&[("index.htm", b"x"), ("a.html", b"y")]);
        assert_eq!(check_bundle("b.ZIP", &zip).unwrap().entry, "index.htm");
        let zip = zip_of(&[("Index.HTML", b"x"), ("a.html", b"y")]);
        assert_eq!(check_bundle("b.zip", &zip).unwrap().entry, "Index.HTML");
    }

    #[test]
    fn a_chosen_entry_overrides_the_rule() {
        let zip = zip_of(&[
            ("a.html", b"<title>A</title>"),
            ("b.html", b"<title>B</title>"),
            ("pages/c.htm", b"<title>C</title>"),
            ("x.css", b"p{}"),
        ]);
        let root = tempfile::tempdir().unwrap();
        for (entry, title) in [("b.html", "B"), ("pages/c.htm", "C")] {
            let bundle = unpack("b.zip", &zip, &root.path().join(entry), Some(entry)).unwrap();
            assert_eq!(bundle.entry, entry);
            assert_eq!(bundle.title.as_deref(), Some(title));
        }
        // Only a stored HTML file can be the entry.
        for entry in ["x.css", "nope.html", "../a.html"] {
            let dir = root.path().join("refused");
            assert_eq!(
                key(unpack("b.zip", &zip, &dir, Some(entry))),
                "error.html_no_entry",
                "{entry}"
            );
            assert!(!dir.exists());
        }
        // A single page is stored as index.html.
        let page = b"<title>S</title>".as_slice();
        let dir = root.path().join("single");
        assert_eq!(
            unpack("s.html", page, &dir, Some("index.html"))
                .unwrap()
                .entry,
            "index.html"
        );
        // From a file, the same.
        let file = root.path().join("up.zip");
        std::fs::write(&file, &zip).unwrap();
        let bundle = unpack_file("up.zip", &file, &root.path().join("f"), Some("b.html")).unwrap();
        assert_eq!(bundle.entry, "b.html");
    }

    #[test]
    fn the_only_root_page_is_the_entry() {
        let zip = zip_of(&[("demo.html", b"x"), ("pages/b.html", b"y")]);
        assert_eq!(check_bundle("b.zip", &zip).unwrap().entry, "demo.html");
    }

    #[test]
    fn a_shared_top_folder_is_stripped() {
        let zip = zip_of(&[("site/index.html", b"x"), ("site/img/a.png", b"p")]);
        let bundle = check_bundle("b.zip", &zip).unwrap();
        assert_eq!(bundle.entry, "index.html");
        assert_eq!(paths(&bundle), ["img/a.png", "index.html"]);
    }

    #[test]
    fn no_entry_is_refused() {
        for files in [
            &[("a.html", &b"a"[..]), ("b.html", &b"b"[..])][..],
            &[("pages/a.html", &b"a"[..]), ("css/x.css", &b"b"[..])][..],
            &[("readme.md", &b"a"[..]), ("x.css", &b"b"[..])][..],
        ] {
            assert_eq!(
                key(check_bundle("b.zip", &zip_of(files))),
                "error.html_no_entry"
            );
        }
    }

    #[test]
    fn other_file_types_are_skipped_and_listed() {
        let zip = zip_of(&[
            ("index.html", b"x"),
            ("z/tool.EXE", b"MZ"),
            ("a.php", b"<?php"),
            ("Makefile", b"all:"),
            ("font.WOFF2", b"w"),
            ("app.mjs", b"m"),
        ]);
        let bundle = check_bundle("b.zip", &zip).unwrap();
        assert_eq!(bundle.skipped, ["Makefile", "a.php", "z/tool.EXE"]);
        assert_eq!(paths(&bundle), ["app.mjs", "font.WOFF2", "index.html"]);
    }

    #[test]
    fn archive_errors_keep_their_keys() {
        assert_eq!(
            key(check_bundle("b.zip", b"not a zip")),
            "error.zip_not_zip"
        );
    }

    #[test]
    fn too_large_uploads_are_refused() {
        let page = vec![b' '; HTML_FILE_MAX + 1];
        assert_eq!(
            key(check_bundle("a.html", &page)),
            "error.html_file_too_large"
        );
        assert!(check_bundle("a.html", &page[..HTML_FILE_MAX]).is_ok());
        let zip = vec![0_u8; HTML_ZIP_MAX + 1];
        assert_eq!(key(check_bundle("a.zip", &zip)), "error.html_too_large");
    }

    #[test]
    fn a_zip_is_written_to_the_folder_file_by_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("v");
        let zip = zip_of(&[
            ("site/index.html", b"<title>T</title><p>hello</p>"),
            ("site/css/a.css", b"p{}"),
            ("site/tool.exe", b"MZ"),
        ]);
        let bundle = unpack("b.zip", &zip, &dir, None).unwrap();
        assert_eq!(bundle.entry, "index.html");
        assert_eq!(bundle.size_bytes, 28 + 3);
        assert_eq!(bundle.title.as_deref(), Some("T"));
        assert_eq!(bundle.text, "hello");
        assert_eq!(std::fs::read(dir.join("css/a.css")).unwrap(), b"p{}");
        assert!(!dir.join("tool.exe").exists());
    }

    #[test]
    fn html_files_in_a_zip_over_10_mib_are_refused() {
        let big = vec![b' '; HTML_FILE_MAX + 1];
        for path in ["index.html", "pages/big.HTM"] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("v");
            let zip = if path == "index.html" {
                stored_zip(&[("a.css", b"p{}"), (path, &big)])
            } else {
                stored_zip(&[("a.css", b"p{}"), ("index.html", b"x"), (path, &big)])
            };
            match unpack("b.zip", &zip, &dir, None) {
                Err(ServiceError::Refused { key, detail }) => {
                    assert_eq!(key, "error.html_entry_too_large");
                    assert_eq!(detail.as_deref(), Some(path));
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
            assert!(!dir.exists(), "{path}: the folder is removed");
        }
        // At the limit is fine, and other files may be larger.
        let at_limit = vec![b' '; HTML_FILE_MAX];
        let zip = stored_zip(&[("index.html", &at_limit), ("v.mp3", &big)]);
        assert!(check_bundle("b.zip", &zip).is_ok());
    }

    #[test]
    fn a_skipped_file_is_not_inflated_or_checked() {
        // Zeros compress far past the ratio cap; the file is never stored.
        let zip = zip_of(&[("index.html", b"x"), ("video.mp4", &vec![0u8; 1024 * 1024])]);
        let bundle = check_bundle("b.zip", &zip).unwrap();
        assert_eq!(bundle.skipped, ["video.mp4"]);
        assert_eq!(paths(&bundle), ["index.html"]);
    }

    #[test]
    fn a_refused_zip_leaves_no_folder() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("v");
        // The first file is written before the ratio bomb is found.
        let zip = zip_of(&[("index.html", b"x"), ("zeros.css", &vec![0u8; 1024 * 1024])]);
        assert_eq!(key(unpack("b.zip", &zip, &dir, None)), "error.zip_ratio");
        assert!(!dir.exists());
        assert_eq!(
            key(unpack("b.zip", b"nope", &dir, None)),
            "error.zip_not_zip"
        );
        assert!(!dir.exists());
        let zip = zip_of(&[("a.html", b"a"), ("b.html", b"b")]);
        assert_eq!(
            key(unpack("b.zip", &zip, &dir, None)),
            "error.html_no_entry"
        );
        assert!(!dir.exists());
    }

    #[test]
    fn title_and_text_skip_code_and_decode_entities() {
        let page = br#"<!DOCTYPE html><html><head>
            <TITLE> Fish &amp; Chips &#8212; &#x41;&lt;b&gt; </TITLE>
            <style>body { content: "stylish" }</style>
            <script type="module">if (a < b) { document.write("<p>scripted</p>") }</script>
            </head><body>
            <!-- a hidden <p>comment</p> -->
            <noscript>enable js</noscript>
            <template><p>templated</p></template>
            <h1 class='x' data-a="1>2">Hello&nbsp;world</h1>
            <p>Tom &quot;Cat&quot; &amp; Jerry&apos;s <b>bo</b>ld 3 < 4 &unknown; &#0; &#xZZ;</p>
            <p>line<br>break</p><div>one</div><div>two</div>
            </body></html>"#;
        let PageText { title, text } = page_text(page);
        assert_eq!(title.as_deref(), Some("Fish & Chips — A<b>"));
        assert_eq!(
            text,
            "Hello world Tom \"Cat\" & Jerry's bold 3 < 4 &unknown; &#0; &#xZZ; line break one two"
        );
    }

    #[test]
    fn missing_blank_and_long_titles() {
        assert_eq!(page_text(b"<p>x</p>").title, None);
        assert_eq!(page_text(b"<title>  </title>").title, None);
        let long = format!("<title>{}</title>", "é".repeat(300));
        assert_eq!(
            page_text(long.as_bytes()).title.unwrap().chars().count(),
            200
        );
        // The first title wins; an unclosed one runs to the end.
        assert_eq!(
            page_text(b"<title>A</title><title>B</title>")
                .title
                .as_deref(),
            Some("A")
        );
        assert_eq!(page_text(b"<title>open").title.as_deref(), Some("open"));
    }

    #[test]
    fn text_is_capped_and_unterminated_markup_is_safe() {
        let long = "word ".repeat(30_000);
        let text = page_text(long.as_bytes()).text;
        assert_eq!(text.chars().count(), MAX_TEXT_CHARS - 1);
        assert!(text.ends_with("word"));
        for page in [
            &b"<p"[..],
            b"<",
            b"<!--",
            b"<script>",
            b"a<b",
            b"<a href=\"x>",
            b"\xff\xfe<p>bad utf8</p>",
            b"&",
            b"&#x110000;",
        ] {
            let _ = page_text(page);
        }
        assert_eq!(page_text(b"\xff<p>ok</p>").text, "\u{fffd} ok");
    }

    #[test]
    fn excerpts_end_at_a_word_boundary() {
        assert_eq!(excerpt("one two three", 9), "one two");
        assert_eq!(excerpt("one two three", 7), "one two");
        assert_eq!(excerpt("one two three", 13), "one two three");
        assert_eq!(excerpt("  a \n b  ", 10), "a b");
        assert_eq!(excerpt("", 10), "");
        assert_eq!(excerpt("abcdefghij klm", 4), "abcd");
        let long = "lời chào ".repeat(100);
        let cut = excerpt(&long, EXCERPT_CHARS);
        assert!(cut.chars().count() <= EXCERPT_CHARS);
        assert_eq!(cut.chars().count(), 300, "{cut}");
        assert!(long.starts_with(&cut) && long[cut.len()..].starts_with(' '));
        assert_eq!(word_count(" a b\tc\n"), 3);
    }

    #[test]
    fn display_modes_round_trip() {
        for mode in [DisplayMode::Embedded, DisplayMode::Fullscreen] {
            assert_eq!(DisplayMode::parse(mode.as_str()), Some(mode));
        }
    }

    #[test]
    fn every_error_key_has_a_message() {
        use crate::render::i18n::{Locale, translate};
        for key in [
            "error.html_type",
            "error.html_no_entry",
            "error.html_too_large",
            "error.html_file_too_large",
            "error.html_entry_too_large",
        ] {
            for locale in [Locale::En, Locale::Vi] {
                assert!(translate(locale, key).is_some(), "{key} {locale:?}");
            }
        }
    }

    struct NoPages;

    impl ClearPages for NoPages {
        fn clear_pages(&self) {}
    }

    /// The upload slot is the blocking work's: dropping the request future
    /// (a client that disconnects) while the bundle is being unpacked does
    /// not free it; it is free again once the unpacking ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_upload_slot_is_held_until_the_blocking_work_ends() {
        use std::sync::{Arc, Mutex, mpsc};

        let root = tempfile::tempdir().unwrap();
        let db = crate::db::open(&root.path().join("db.sqlite"), &root.path().join("backups"))
            .await
            .unwrap();
        let pages_dir = root.path().join("pages");
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, release_rx) = (Mutex::new(started_tx), Mutex::new(release_rx));
        staging::set_blocking_hook(Some(Arc::new(move || {
            started_tx.lock().unwrap().send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        })));

        let permit = staging::upload_permit().await;
        let request = tokio::spawn({
            let pages_dir = pages_dir.clone();
            async move {
                let parts = HtmlParts {
                    db: &db,
                    pages_dir,
                    pages: &NoPages,
                };
                let actor = User {
                    id: 1,
                    username: "admin".into(),
                    display_name: "Admin".into(),
                    password_hash: None,
                    role: "admin".into(),
                    locale: None,
                    color_mode: "system".into(),
                    disabled_at: None,
                    last_login_at: None,
                };
                create(
                    &parts,
                    &actor,
                    "p.html",
                    Bytes::from_static(b"<p>x</p>"),
                    permit,
                )
                .await
            }
        });
        // The blocking work has started; now the client goes away.
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());

        // The request future is gone, the unpacking still runs: no slot.
        assert!(staging::try_upload_permit().is_none());
        release_tx.send(()).unwrap();
        // It ends, and the slot comes back.
        let back =
            tokio::time::timeout(std::time::Duration::from_secs(10), staging::upload_permit())
                .await;
        staging::set_blocking_hook(None);
        assert!(back.is_ok(), "the slot was not freed after the work ended");
    }

    #[test]
    fn default_titles_come_from_the_file_name() {
        assert_eq!(title_from_name("My Page.html"), "My Page");
        assert_eq!(title_from_name("x/y/site.v2.zip"), "site.v2");
        assert_eq!(title_from_name(".zip"), ".zip");
    }
}
