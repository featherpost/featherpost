//! Importing a Markdown or HTML upload as a draft, in three steps: the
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
mod session;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::SemaphorePermit;

use crate::db::{self, Db};
use crate::render::i18n::{Locale, translate};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::html_posts::{self, HTML_FILE_MAX, HtmlParts};
use crate::services::media::{self, Stored};
use crate::services::posts::{self, Imported};
use crate::services::slugs::valid_slug;
use crate::services::users::User;
use crate::services::{ClearPages, ServiceError, staging};

use analyse::{base_name, extension, is_html, refused};
use session::{FILES, Meta, State};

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
    pub pages: &'a dyn ClearPages,
    /// The site's time zone, for front matter dates without an offset.
    pub site_tz: jiff::tz::TimeZone,
}

impl ImportParts<'_> {
    /// The parts the HTML post services need.
    pub fn html(&self) -> HtmlParts<'_> {
        HtmlParts {
            db: self.db,
            pages_dir: self.pages_dir.clone(),
            pages: self.pages,
        }
    }
}

/// What an import becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A rich-text post.
    Markdown,
    /// An HTML post.
    Html,
}

/// What happens to one image reference of a Markdown file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Found; will be stored.
    Stored,
    /// Found ignoring case; will be stored.
    Case,
    /// Not in the upload.
    Missing,
    /// `http(s)://`: kept as a remote image, never fetched.
    External,
    /// Not PNG, JPEG, GIF or WebP (SVG, AVIF, HEIC…).
    UnsupportedType,
    /// The bytes are not the image the name says, or too many pixels.
    Invalid,
    /// Over 20 MiB.
    TooLarge,
    /// `data:`, `file:`, `//host`, another scheme, or outside the folder.
    UnsupportedSource,
}

impl Outcome {
    /// The catalog key of its label (`import.result_<outcome>`).
    pub fn key(self) -> &'static str {
        match self {
            Self::Stored => "import.result_stored",
            Self::Case => "import.result_case",
            Self::Missing => "import.result_missing",
            Self::External => "import.result_external",
            Self::UnsupportedType => "import.result_unsupported_type",
            Self::Invalid => "import.result_invalid",
            Self::TooLarge => "import.result_too_large",
            Self::UnsupportedSource => "import.result_unsupported_source",
        }
    }

    /// Whether the image is stored at confirm.
    pub fn found(self) -> bool {
        matches!(self, Self::Stored | Self::Case)
    }

    /// Whether the post shows a "missing image" box in its place.
    pub fn boxed(self) -> bool {
        !self.found() && self != Self::External
    }
}

/// One image reference of the entry file, in document order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRow {
    /// As written in the Markdown.
    pub reference: String,
    /// The upload's file it matched, if any.
    pub found: Option<String>,
    pub outcome: Outcome,
    /// For a missing image: where it was looked for (an added image of
    /// that file name goes there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
}

/// The count chips of the report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Images matched (stored or case).
    pub found: u32,
    /// Images that become a "missing image" box (every other outcome but
    /// external).
    pub missing: u32,
    /// Remote images.
    pub external: u32,
    /// Files skipped (server and browser).
    pub skipped: u32,
}

impl Counts {
    fn of(rows: &[ImageRow], skipped: usize) -> Self {
        let count = |f: &dyn Fn(Outcome) -> bool| {
            u32::try_from(rows.iter().filter(|r| f(r.outcome)).count()).unwrap_or(u32::MAX)
        };
        Self {
            found: count(&|o| o.found()),
            missing: count(&|o| o.boxed()),
            external: count(&|o| o == Outcome::External),
            skipped: u32::try_from(skipped).unwrap_or(u32::MAX),
        }
    }
}

/// Rows left out of each capped list (at most [`LIST_MAX`] are kept).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Truncated {
    pub images: u32,
    pub links_external: u32,
    pub links_dropped: u32,
    pub skipped: u32,
    pub other_markdown: u32,
    pub unused_added: u32,
    pub gps: u32,
    pub front_ignored: u32,
    pub missing_local: u32,
    pub external: u32,
}

/// The front matter of a Markdown file, as the report shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontMatterReport {
    /// `yaml`, `toml`, or none.
    pub format: Option<String>,
    /// Keys used, as written.
    pub used: Vec<String>,
    /// Keys and constructs not used.
    pub ignored: Vec<String>,
    /// Catalog keys (`import.front_*`).
    pub warnings: Vec<String>,
}

/// What the report says about an HTML entry page (report only; M8 decides
/// what is stored).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlReport {
    /// The page's `<title>`.
    pub title: Option<String>,
    /// Local `src`/`href` targets not in the bundle, as written.
    pub missing_local: Vec<String>,
    /// Resources loaded from other sites (`http(s)://`, `//host`).
    pub external: Vec<String>,
}

/// What an upload holds and what confirming it will do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The upload's file name.
    pub name: String,
    pub kind: Kind,
    /// Size of the upload.
    pub size_bytes: u64,
    /// Files in the upload (1 for a single file).
    pub file_count: u64,
    /// The entry file (a path in the upload; `index.html` for a single
    /// HTML file).
    pub entry: String,
    /// Every Markdown and HTML file: the entry choices.
    pub candidates: Vec<String>,
    /// The entry was picked among several files: the admin should check.
    pub several_entries: bool,
    /// The draft's title.
    pub title: Option<String>,
    /// One row per image reference (Markdown).
    pub images: Vec<ImageRow>,
    /// The chips, over every row (also those past [`LIST_MAX`]).
    pub counts: Counts,
    /// Links kept (`http(s)`).
    pub links_external: Vec<String>,
    /// Link targets dropped (text kept).
    pub links_dropped: Vec<String>,
    /// Files not imported because of their type (server and browser),
    /// sorted.
    pub skipped: Vec<String>,
    /// Markdown files other than the entry: one post per import.
    pub other_markdown: Vec<String>,
    /// Raw HTML tags and blocks dropped.
    pub raw_html_removed: u32,
    pub front: FrontMatterReport,
    /// For an HTML import.
    pub html: Option<HtmlReport>,
    /// Catalog keys (`import.warn_*`).
    pub warnings: Vec<String>,
    /// JPEG files that carry a GPS location (shown as `import.info_gps`:
    /// it is removed when they are stored).
    pub gps: Vec<String>,
    /// Files of the last "add images" upload that matched no missing
    /// image.
    pub unused_added: Vec<String>,
    pub truncated: Truncated,
}

impl Report {
    /// The count chips.
    pub fn counts(&self) -> Counts {
        self.counts
    }
}

/// The draft an import created.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    pub post_id: i64,
    pub kind: Kind,
    /// Distinct images stored.
    pub images_stored: u32,
    /// References shown as a "missing image" box.
    pub images_missing: u32,
    /// Remote images kept.
    pub images_external: u32,
}

/// A session as [`report`] finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReportState {
    Open(Box<Report>),
    /// Already confirmed: go to the post.
    Confirmed(Created),
}

/// An unfinished import, for the upload page's list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub name: String,
    pub kind: Option<Kind>,
    pub entry: Option<String>,
    /// RFC 3339 (UTC).
    pub created_at: String,
}

/// A new session folder, before its upload is written. Pass it to
/// [`start`], or [`SessionDir::discard`] it.
#[derive(Debug)]
pub struct SessionDir {
    id: String,
    dir: PathBuf,
}

impl SessionDir {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Where to write an upload named `name`: `upload.<ext>` in the
    /// session; `error.import_type` for a type that is not accepted.
    pub fn upload_path(&self, name: &str) -> Result<PathBuf, ServiceError> {
        Ok(self.dir.join(format!("upload.{}", accepted_ext(name)?)))
    }

    /// Remove the session (an upload refused before [`start`]).
    pub async fn discard(self) {
        let dir = self.dir;
        // Cleanup only: a folder left behind goes with the next temporary-folder sweep.
        let _ = tokio::task::spawn_blocking(move || staging::remove_dir(&dir)).await;
    }
}

/// An upload written into a session by the web layer.
#[derive(Clone, Debug)]
pub struct UploadFile {
    /// The file name the browser sent.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    /// SHA-256 of the bytes, lowercase hex.
    pub sha256: String,
}

fn internal(err: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(anyhow::anyhow!("{err}"))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ServiceError> {
    tokio::task::spawn_blocking(f).await.map_err(internal)
}

/// The lower-case extension of an upload name when it is accepted.
fn accepted_ext(name: &str) -> Result<String, ServiceError> {
    let ext = extension(base_name(name));
    if ACCEPTED_EXTENSIONS.contains(&ext.as_str()) {
        Ok(ext)
    } else {
        Err(refused("error.import_type"))
    }
}

/// The browser's list of skipped files, trimmed to the field's limits.
fn clean_skipped(lines: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut bytes = 0;
    for line in lines.into_iter().take(SKIPPED_FIELD_MAX_LINES) {
        let line: String = line
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(500)
            .collect();
        if line.is_empty() {
            continue;
        }
        bytes += line.len();
        if bytes > SKIPPED_FIELD_MAX_BYTES {
            break;
        }
        out.push(line);
    }
    out
}

/// Open a new session for `actor` and return its folder, where the web
/// layer writes the upload ([`SessionDir::upload_path`]). Expired
/// sessions of the user are removed, and the oldest unfinished ones so
/// that at most [`MAX_OPEN_SESSIONS`] remain with the new one. `permit`
/// is the upload slot, held by the blocking work and given back (then
/// handed to [`start`]): no other session is being analysed or confirmed
/// while one is removed, even when the request is dropped meanwhile.
pub async fn new_session(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
) -> Result<(SessionDir, SemaphorePermit<'static>), ServiceError> {
    let (tmp, owner, now) = (parts.tmp_dir.clone(), actor.id, jiff::Timestamp::now());
    let (result, permit) = blocking(move || {
        let result = new_session_blocking(&tmp, owner, now);
        (result, permit)
    })
    .await?;
    result.map(|session| (session, permit))
}

fn new_session_blocking(
    tmp: &Path,
    owner: i64,
    now: jiff::Timestamp,
) -> Result<SessionDir, ServiceError> {
    session_hook(tmp);
    std::fs::create_dir_all(tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
    let mut mine = Vec::new();
    for (_, dir) in session::list(tmp) {
        let Ok(meta) = session::read_meta(&dir) else {
            continue;
        };
        if meta.owner != owner {
            continue;
        }
        if meta.expired(now) {
            staging::remove_dir(&dir);
        } else if meta.state != State::Confirmed {
            mine.push((meta.created_at().unwrap_or(now), dir));
        }
    }
    mine.sort();
    while mine.len() >= MAX_OPEN_SESSIONS {
        let (_, oldest) = mine.remove(0);
        staging::remove_dir(&oldest);
    }
    let id = session::new_id();
    let dir = session::dir_of(tmp, &id);
    std::fs::create_dir(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    if let Err(err) = session::write_meta(&dir, &Meta::new(owner, now)) {
        staging::remove_dir(&dir);
        return Err(err.into());
    }
    Ok(SessionDir { id, dir })
}

/// Analyse the upload written into `session` and store its report; returns
/// the session id. The kind and entry come from the file list (a single
/// file, or the zip's names); a Markdown bundle is unpacked into `files/`
/// (allowed files only). `client_skipped` lists the files the browser left
/// out. Any refusal removes the session. `permit` is the heavy upload
/// slot, held by the blocking work. For an `actor` who may not import HTML
/// a single HTML file, or a zip with no Markdown file, is refused
/// (`import.html_not_allowed`), and a zip's entry is chosen among its
/// Markdown files.
pub async fn start(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    session: SessionDir,
    upload: UploadFile,
    client_skipped: Vec<String>,
) -> Result<String, ServiceError> {
    let SessionDir { id, dir } = session;
    let (owner, tz, now) = (actor.id, parts.site_tz.clone(), jiff::Timestamp::now());
    let html_allowed = access::can(actor, Perm::ImportHtml);
    let work_dir = dir.clone();
    let (result, _permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let started = start_blocking(&work_dir, owner, html_allowed, &upload, client_skipped);
        let result = started.and_then(|meta| {
            let analysis = analyse::analyse(&work_dir, &meta, &tz, now)?;
            Ok((meta, analysis))
        });
        if result.is_err() {
            staging::remove_dir(&work_dir);
        }
        (result, permit)
    })
    .await
    .map_err(internal)?;
    let (meta, analysis) = result?;
    let stored = finish_analysis(parts, actor, &dir, meta, analysis).await;
    if stored.is_err() {
        let dir = dir.clone();
        // Cleanup only: a folder left behind goes with the next temporary-folder sweep.
        let _ = blocking(move || staging::remove_dir(&dir)).await;
    }
    stored.map(|()| id)
}

fn start_blocking(
    dir: &Path,
    owner: i64,
    html_allowed: bool,
    upload: &UploadFile,
    client_skipped: Vec<String>,
) -> Result<Meta, ServiceError> {
    let mut meta = session::read_meta(dir)?;
    if meta.owner != owner || meta.state != State::Uploading {
        return Err(ServiceError::NotFound);
    }
    let name = base_name(&upload.name).to_string();
    let ext = accepted_ext(&name)?;
    meta.ext = ext.clone();
    let target = meta.upload_path(dir);
    if upload.path != target {
        std::fs::rename(&upload.path, &target)
            .with_context(|| format!("cannot move the upload to {}", target.display()))?;
    }
    let size = std::fs::metadata(&target)
        .with_context(|| format!("cannot read {}", target.display()))?
        .len();
    if size > IMPORT_UPLOAD_MAX {
        return Err(refused("error.import_too_large"));
    }
    meta.name = name.clone();
    meta.size = size;
    meta.sha256 = upload.sha256.clone();
    meta.client_skipped = clean_skipped(client_skipped);
    let files_dir = dir.join(FILES);
    match ext.as_str() {
        "md" | "markdown" => {
            if size > MD_FILE_MAX as u64 {
                return Err(refused("error.import_md_too_large"));
            }
            let entry = analyse::entry_name(&name);
            std::fs::create_dir_all(&files_dir)
                .with_context(|| format!("cannot create {}", files_dir.display()))?;
            std::fs::copy(&target, files_dir.join(&entry))
                .with_context(|| format!("cannot copy {}", target.display()))?;
            meta.kind = Some(Kind::Markdown);
            meta.candidates = vec![entry.clone()];
            meta.unpacked = Some(session::Unpacked {
                files: vec![entry.clone()],
                skipped: Vec::new(),
            });
            meta.entry = Some(entry);
            meta.file_count = 1;
        }
        "html" | "htm" => {
            if !html_allowed {
                return Err(refused("import.html_not_allowed"));
            }
            if size > HTML_FILE_MAX as u64 {
                return Err(refused("error.html_file_too_large"));
            }
            meta.kind = Some(Kind::Html);
            meta.entry = Some("index.html".to_string());
            meta.candidates = vec!["index.html".to_string()];
            meta.file_count = 1;
        }
        _ => {
            let file = std::fs::File::open(&target)
                .with_context(|| format!("cannot open {}", target.display()))?;
            let listing = fp_theme::archive::list_zip(
                std::io::BufReader::new(file),
                &html_posts::HTML_ZIP_LIMITS,
            )?;
            meta.file_count = listing.len() as u64;
            // A path equal to an earlier one but for case is not unpacked
            // (see `unpack_markdown`), so it is no entry choice either.
            let listing = analyse::without_case_twins(listing);
            // Someone who may not import HTML gets a Markdown entry or none.
            let choosable: Vec<String> = listing
                .iter()
                .filter(|path| html_allowed || !is_html(path))
                .cloned()
                .collect();
            let (kind, entry, several) = analyse::choose_entry(&choosable).ok_or_else(|| {
                if listing.iter().any(|path| is_html(path)) && !html_allowed {
                    refused("import.html_not_allowed")
                } else {
                    refused("error.import_no_entry")
                }
            })?;
            meta.candidates = analyse::candidates(&listing);
            meta.kind = Some(kind);
            meta.entry = Some(entry);
            meta.auto_several = several;
            if kind == Kind::Markdown {
                meta.unpacked = Some(analyse::unpack_markdown(&target, &files_dir)?);
            }
        }
    }
    Ok(meta)
}

/// Add the database checks to an analysis (the front matter slug) and, for
/// an `actor` who may not import HTML, the warning that the HTML entries
/// are refused; then store the report and the session as open.
async fn finish_analysis(
    parts: &ImportParts<'_>,
    actor: &User,
    dir: &Path,
    mut meta: Meta,
    analysis: analyse::Analysis,
) -> Result<(), ServiceError> {
    let mut report = analysis.report;
    if !access::can(actor, Perm::ImportHtml) && meta.candidates.iter().any(|c| is_html(c)) {
        report.warnings.push("import.html_not_allowed".to_string());
    }
    if let Some(slug) = analysis.front_slug {
        if !valid_slug(&slug) {
            report.warnings.push("import.warn_slug_invalid".to_string());
        } else if repo::posts::slug_taken(&parts.db.read, &slug, None).await? {
            report.warnings.push("import.warn_slug_taken".to_string());
        }
    }
    meta.state = State::Open;
    let dir = dir.to_path_buf();
    blocking(move || {
        session::write_report(&dir, &report)?;
        session::write_meta(&dir, &meta)
    })
    .await??;
    Ok(())
}

/// The open session `id` of `actor` (checked on a blocking thread).
async fn load_open(
    parts: &ImportParts<'_>,
    actor: &User,
    id: &str,
) -> Result<(PathBuf, Meta), ServiceError> {
    let (tmp, owner, id) = (parts.tmp_dir.clone(), actor.id, id.to_string());
    blocking(move || {
        let (dir, meta) = session::load(&tmp, owner, &id, jiff::Timestamp::now())?;
        match meta.state {
            State::Open => Ok((dir, meta)),
            State::Confirmed => Err(ServiceError::Conflict("confirmed")),
            State::Uploading => Err(ServiceError::NotFound),
        }
    })
    .await?
}

/// The report of session `id`, or the draft it already became.
pub async fn report(
    parts: &ImportParts<'_>,
    actor: &User,
    id: &str,
) -> Result<ReportState, ServiceError> {
    let (tmp, owner, id) = (parts.tmp_dir.clone(), actor.id, id.to_string());
    blocking(move || {
        let (dir, meta) = session::load(&tmp, owner, &id, jiff::Timestamp::now())?;
        match (meta.state, meta.created) {
            (State::Confirmed, Some(created)) => Ok(ReportState::Confirmed(created)),
            (State::Open, _) => Ok(ReportState::Open(Box::new(session::read_report(&dir)?))),
            _ => Err(ServiceError::NotFound),
        }
    })
    .await?
}

/// Make `entry` (one of the report's `candidates`) the entry file and
/// analyse again; the kind follows the file (a Markdown entry unpacks the
/// bundle first). Another file is `InvalidInput("error.import_entry")`; an
/// HTML entry for an `actor` who may not import HTML is refused
/// (`import.html_not_allowed`). A refused analysis leaves the session as it
/// was.
pub async fn set_entry(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    id: &str,
    entry: &str,
) -> Result<(), ServiceError> {
    let (dir, mut meta) = load_open(parts, actor, id).await?;
    if !meta.candidates.iter().any(|c| c == entry) {
        return Err(ServiceError::InvalidInput("error.import_entry"));
    }
    let kind = analyse::kind_of(entry);
    if kind == Kind::Html && !access::can(actor, Perm::ImportHtml) {
        return Err(refused("import.html_not_allowed"));
    }
    meta.kind = Some(kind);
    meta.entry = Some(entry.to_string());
    meta.entry_chosen = true;
    let (tz, now, work_dir) = (parts.site_tz.clone(), jiff::Timestamp::now(), dir.clone());
    let (result, _permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let result = (|| {
            if kind == Kind::Markdown && meta.unpacked.is_none() {
                let upload = meta.upload_path(&work_dir);
                meta.unpacked = Some(analyse::unpack_markdown(&upload, &work_dir.join(FILES))?);
            }
            let unpacked = meta.unpacked.as_ref();
            if kind == Kind::Markdown
                && !unpacked.is_some_and(|u| u.files.iter().any(|f| meta.entry.as_ref() == Some(f)))
            {
                return Err(ServiceError::InvalidInput("error.import_entry"));
            }
            let analysis = analyse::analyse(&work_dir, &meta, &tz, now)?;
            Ok::<_, ServiceError>((meta, analysis))
        })();
        (result, permit)
    })
    .await
    .map_err(internal)?;
    let (meta, analysis) = result?;
    finish_analysis(parts, actor, &dir, meta, analysis).await
}

/// Where the web layer writes an "add missing images" upload named `name`
/// for session `id` (a Markdown session): `added.<ext>`. Only images and
/// zips are accepted (`error.import_add_type`); an HTML session is
/// `Conflict("wrong_kind")`.
pub async fn added_upload_path(
    parts: &ImportParts<'_>,
    actor: &User,
    id: &str,
    name: &str,
) -> Result<PathBuf, ServiceError> {
    let (dir, meta) = load_open(parts, actor, id).await?;
    if meta.kind != Some(Kind::Markdown) {
        return Err(ServiceError::Conflict("wrong_kind"));
    }
    let ext = extension(base_name(name));
    if !ADD_EXTENSIONS.contains(&ext.as_str()) {
        return Err(refused("error.import_add_type"));
    }
    Ok(dir.join(format!("added.{ext}")))
}

/// Add images (one image or a zip of images) to a Markdown session: each
/// file whose name equals, ignoring case, the file name of exactly one
/// missing image, or of one file whose check failed (invalid, too large),
/// is placed where that image was looked for (replacing the failed file);
/// the others are listed in `unused_added`. Then analyse again. The upload
/// is removed afterwards; a refused analysis removes the placed images too
/// and puts the replaced files back.
pub async fn add_files(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    id: &str,
    upload: UploadFile,
) -> Result<(), ServiceError> {
    let (dir, meta) = match load_open(parts, actor, id).await {
        Ok(found) => found,
        Err(err) => {
            let path = upload.path.clone();
            // The upload copy is not needed; a leftover goes with the session folder.
            let _ = blocking(move || std::fs::remove_file(path)).await;
            return Err(err);
        }
    };
    let (tz, now, work_dir) = (parts.site_tz.clone(), jiff::Timestamp::now(), dir.clone());
    let (result, _permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let result = add_files_blocking(&work_dir, meta, &upload, &tz, now);
        // The upload copy is read; a leftover goes with the session folder.
        let _ = std::fs::remove_file(&upload.path);
        (result, permit)
    })
    .await
    .map_err(internal)?;
    let (meta, analysis) = result?;
    finish_analysis(parts, actor, &dir, meta, analysis).await
}

fn add_files_blocking(
    dir: &Path,
    mut meta: Meta,
    upload: &UploadFile,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
) -> Result<(Meta, analyse::Analysis), ServiceError> {
    if meta.kind != Some(Kind::Markdown) {
        return Err(ServiceError::Conflict("wrong_kind"));
    }
    let ext = extension(base_name(&upload.name));
    if !ADD_EXTENSIONS.contains(&ext.as_str()) {
        return Err(refused("error.import_add_type"));
    }
    let entry = meta
        .entry
        .clone()
        .ok_or_else(|| anyhow::anyhow!("import session without an entry"))?;
    let mut unpacked = meta
        .unpacked
        .clone()
        .ok_or_else(|| anyhow::anyhow!("Markdown import session not unpacked"))?;
    let prepared = analyse::prepare(dir, &unpacked.files, &entry)?;
    // Lower-case file name → the distinct places missing images were
    // looked for, and the files whose check failed (replaced when added).
    let mut wanted: HashMap<String, Vec<String>> = HashMap::new();
    let mut failed: HashSet<String> = HashSet::new();
    for row in prepared.rows() {
        let target = match (row.outcome, row.resolved, row.found) {
            (Outcome::Missing, Some(resolved), _) => resolved,
            (Outcome::Invalid | Outcome::TooLarge, _, Some(found)) => {
                failed.insert(found.clone());
                found
            }
            _ => continue,
        };
        let name = target.rsplit('/').next().unwrap_or(&target).to_lowercase();
        let places = wanted.entry(name).or_default();
        if !places.contains(&target) {
            places.push(target);
        }
    }
    let files_dir = dir.join(FILES);
    let (mut placed, mut unused) = (Vec::<String>::new(), Vec::new());
    // Failed files moved aside for their replacement: put back on failure.
    let mut aside: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut place = |path: &str, reader: &mut dyn std::io::Read| -> Result<(), ServiceError> {
        let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
        let target = match wanted.get(&name).map(Vec::as_slice) {
            Some([only])
                if analyse::is_image_name(path)
                    && !placed.contains(only)
                    && !only.split('/').any(|s| s.contains(['\\', ':', '\0'])) =>
            {
                only.clone()
            }
            _ => {
                unused.push(path.to_string());
                return Ok(());
            }
        };
        let file = files_dir.join(&target);
        if failed.contains(&target) && file.symlink_metadata().is_ok_and(|m| m.is_file()) {
            let backup = dir.join(format!("replaced-{}", aside.len()));
            std::fs::rename(&file, &backup)
                .with_context(|| format!("cannot move {}", file.display()))?;
            aside.push((backup, file.clone()));
        }
        if file.symlink_metadata().is_ok() {
            unused.push(path.to_string());
            return Ok(());
        }
        // A folder of the path that is a file in the upload: nowhere to put it.
        if let Some(parent) = file.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            unused.push(path.to_string());
            return Ok(());
        }
        let mut out = std::fs::File::create_new(&file)
            .with_context(|| format!("cannot write {}", file.display()))?;
        placed.push(target);
        std::io::copy(
            &mut std::io::Read::take(reader, media::IMAGE_MAX + 1),
            &mut out,
        )
        .with_context(|| format!("cannot write {}", file.display()))?;
        Ok(())
    };
    let source = std::fs::File::open(&upload.path)
        .with_context(|| format!("cannot open {}", upload.path.display()))?;
    let result = if ext == "zip" {
        fp_theme::archive::visit_zip(
            std::io::BufReader::new(source),
            &html_posts::HTML_ZIP_LIMITS,
            |path, reader| place(path, reader),
        )
    } else {
        let mut source = source;
        place(base_name(&upload.name), &mut source)
    };
    let remove_placed = |placed: &[String]| {
        for p in placed {
            // Cleanup only: a file already gone, or one left behind, changes no result here.
            let _ = std::fs::remove_file(files_dir.join(p));
        }
        for (backup, file) in &aside {
            // Putting back a file the upload replaced: a failure leaves the
            // session without that file, so it is logged.
            if let Err(err) = std::fs::rename(backup, file) {
                tracing::warn!(%err, file = %file.display(), "import: cannot put a replaced file back");
            }
        }
    };
    if let Err(err) = result {
        remove_placed(&placed);
        return Err(err);
    }
    unused.sort();
    for p in &placed {
        if !unpacked.files.contains(p) {
            unpacked.files.push(p.clone());
        }
    }
    meta.unpacked = Some(unpacked);
    meta.unused_added = unused;
    match analyse::analyse(dir, &meta, tz, now) {
        Ok(analysis) => {
            for (backup, _) in &aside {
                // The import is analysed: the moved-aside copies are no longer needed; a leftover goes with the session.
                let _ = std::fs::remove_file(backup);
            }
            Ok((meta, analysis))
        }
        Err(err) => {
            remove_placed(&placed);
            Err(err)
        }
    }
}

/// Create the draft of session `id`. Markdown: the images found are
/// stored, then the post, its media rows and references and the audit
/// row are written in one transaction; missing images become boxes
/// labelled in `locale`. HTML: an HTML post through `html_posts`, with the
/// chosen entry. The session then keeps only its `meta.json`, so a second
/// confirm returns the same draft. An HTML session of an `actor` who may
/// not import HTML is refused (`import.html_not_allowed`).
///
/// The work runs in a task of its own that owns `permit` (the upload
/// slot) until the session is marked: a caller that goes away (the client
/// disconnects) does not stop it half-way, and a second confirm of the
/// same session waits for the slot and then finds it confirmed.
pub async fn confirm(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    id: &str,
    locale: Locale,
) -> Result<Created, ServiceError> {
    let job = ConfirmJob {
        db: parts.db.clone(),
        tmp_dir: parts.tmp_dir.clone(),
        media_dir: parts.media_dir.clone(),
        pages_dir: parts.pages_dir.clone(),
        site_tz: parts.site_tz.clone(),
        actor: actor.clone(),
        id: id.to_string(),
        locale,
    };
    tokio::spawn(job.run(permit)).await.map_err(internal)?
}

/// Creating a draft changes nothing readers see, so the page cache is
/// left alone (neither `posts::create_imported` nor `html_posts`' create
/// clears it).
struct KeepPages;

impl ClearPages for KeepPages {
    fn clear_pages(&self) {}
}

/// What a confirm needs, owned, so it can run in its own task.
struct ConfirmJob {
    db: Db,
    tmp_dir: PathBuf,
    media_dir: PathBuf,
    pages_dir: PathBuf,
    site_tz: jiff::tz::TimeZone,
    actor: User,
    id: String,
    locale: Locale,
}

impl ConfirmJob {
    async fn run(self, permit: SemaphorePermit<'static>) -> Result<Created, ServiceError> {
        let parts = ImportParts {
            db: &self.db,
            tmp_dir: self.tmp_dir.clone(),
            media_dir: self.media_dir.clone(),
            pages_dir: self.pages_dir.clone(),
            pages: &KeepPages,
            site_tz: self.site_tz.clone(),
        };
        confirm_holding(&parts, &self.actor, permit, &self.id, self.locale).await
    }
}

/// [`confirm`]'s work; `permit` is held until the session is marked.
async fn confirm_holding(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    id: &str,
    locale: Locale,
) -> Result<Created, ServiceError> {
    let (dir, meta) = match load_open(parts, actor, id).await {
        Err(ServiceError::Conflict("confirmed")) => {
            let (tmp, owner, id) = (parts.tmp_dir.clone(), actor.id, id.to_string());
            return blocking(move || {
                let (_, meta) = session::load(&tmp, owner, &id, jiff::Timestamp::now())?;
                meta.created
                    .ok_or_else(|| internal("confirmed import session without its draft"))
            })
            .await?;
        }
        other => other?,
    };
    let (created, _permit) = match meta.kind {
        Some(Kind::Html) => {
            if !access::can(actor, Perm::ImportHtml) {
                return Err(refused("import.html_not_allowed"));
            }
            confirm_html(parts, actor, permit, &dir, &meta).await?
        }
        _ => {
            access::require(actor, Perm::ImportText)?;
            confirm_markdown(parts, actor, permit, &dir, &meta, locale).await?
        }
    };
    let mut meta = meta;
    meta.state = State::Confirmed;
    meta.created = Some(created);
    let marked = blocking(move || {
        let written = session::write_meta(&dir, &meta);
        if written.is_ok() {
            session::keep_only_meta(&dir);
        }
        written
    })
    .await;
    if let Err(err) = marked.map_err(anyhow::Error::from).and_then(|r| r) {
        // The draft exists; a retry could make a second one (accepted).
        tracing::error!(error = %err, post_id = created.post_id, "cannot mark an import as confirmed");
    }
    Ok(created)
}

fn import_detail(meta: &Meta, stored: u32, missing: u32, external: u32) -> serde_json::Value {
    json!({
        "name": meta.name,
        "entry": meta.entry,
        "sha256": meta.sha256,
        "images_stored": stored,
        "images_missing": missing,
        "images_external": external,
    })
}

async fn confirm_html(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    dir: &Path,
    meta: &Meta,
) -> Result<(Created, SemaphorePermit<'static>), ServiceError> {
    let upload = meta.upload_path(dir);
    let entry = (meta.ext == "zip")
        .then_some(meta.entry.as_deref())
        .flatten();
    let (post_id, permit) = html_posts::create_from_path(
        &parts.html(),
        actor,
        permit,
        &meta.name,
        &upload,
        entry,
        Some(import_detail(meta, 0, 0, 0)),
    )
    .await?;
    let created = Created {
        post_id,
        kind: Kind::Html,
        images_stored: 0,
        images_missing: 0,
        images_external: 0,
    };
    Ok((created, permit))
}

/// A Markdown import with its images stored, ready for the transaction.
struct StoredImport {
    content_json: String,
    fields: analyse::DraftFields,
    /// (session path, stored file, check) of each image.
    images: Vec<(String, Stored, media::Checked)>,
    missing: u32,
    external: u32,
}

impl StoredImport {
    /// Distinct files stored (two paths may hold the same bytes).
    fn distinct_files(&self) -> u32 {
        let files: std::collections::HashSet<&str> = self
            .images
            .iter()
            .map(|(_, f, _)| f.path.as_str())
            .collect();
        u32::try_from(files.len()).unwrap_or(u32::MAX)
    }
}

async fn confirm_markdown(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    dir: &Path,
    meta: &Meta,
    locale: Locale,
) -> Result<(Created, SemaphorePermit<'static>), ServiceError> {
    let label = translate(locale, "import.missing_placeholder")
        .unwrap_or("Missing image: {path}")
        .to_string();
    let (work_dir, work_meta) = (dir.to_path_buf(), meta.clone());
    let media_dir = parts.media_dir.clone();
    let (tz, now) = (parts.site_tz.clone(), jiff::Timestamp::now());
    // Paths of the media files this confirm created: removed on failure.
    let (result, permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let mut created = Vec::new();
        let result = store_images(
            &work_dir,
            &work_meta,
            &media_dir,
            &label,
            &tz,
            now,
            &mut created,
        );
        (
            result
                .map_err(|e| (e, created.clone()))
                .map(|s| (s, created)),
            permit,
        )
    })
    .await
    .map_err(internal)?;
    let (stored, mut created) = match result {
        Ok(ok) => ok,
        Err((err, created)) => {
            media::remove_unused_files(parts.db, &parts.media_dir, created).await;
            return Err(err);
        }
    };
    let written = write_markdown_post(parts, actor, dir, meta, &stored, &mut created).await;
    match written {
        Ok(post_id) => {
            let created = Created {
                post_id,
                kind: Kind::Markdown,
                images_stored: stored.distinct_files(),
                images_missing: stored.missing,
                images_external: stored.external,
            };
            Ok((created, permit))
        }
        Err(err) => {
            media::remove_unused_files(parts.db, &parts.media_dir, created).await;
            Err(err)
        }
    }
}

/// Resolve and check the entry's images, store each in the media store
/// (`created` gets the files that did not exist), and convert the entry
/// with their URLs.
fn store_images(
    dir: &Path,
    meta: &Meta,
    media_dir: &Path,
    label: &str,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
    created: &mut Vec<String>,
) -> Result<StoredImport, ServiceError> {
    let entry = meta
        .entry
        .clone()
        .ok_or_else(|| anyhow::anyhow!("import session without an entry"))?;
    let unpacked = meta
        .unpacked
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Markdown import session not unpacked"))?;
    let prepared = analyse::prepare(dir, &unpacked.files, &entry)?;
    let files_dir = dir.join(FILES);
    let mut urls = HashMap::new();
    let mut images = Vec::new();
    for image in &prepared.images {
        // One image at a time under the image work slot: the media job
        // gets a turn between them.
        let _work = staging::image_work_permit_blocking()?;
        let stored = media::store_file(
            media_dir,
            &files_dir.join(&image.path),
            image.checked.format,
        )?;
        if stored.created_file {
            created.push(stored.path.clone());
        }
        urls.insert(image.path.clone(), media::media_url(&stored.path));
        images.push((image.path.clone(), stored, image.checked));
    }
    let converted = analyse::convert_with(&prepared, &urls, &|r: &str| label.replace("{path}", r))?;
    let rows = prepared.rows();
    let count = |f: &dyn Fn(Outcome) -> bool| {
        u32::try_from(rows.iter().filter(|r| f(r.outcome)).count()).unwrap_or(u32::MAX)
    };
    let content_json = serde_json::to_string(&converted.doc).map_err(anyhow::Error::from)?;
    Ok(StoredImport {
        content_json,
        fields: analyse::draft_fields(&converted, &meta.name, tz, now),
        images,
        missing: count(&|o| o.boxed()),
        external: count(&|o| o == Outcome::External),
    })
}

/// The one write transaction of a Markdown confirm: media rows, a check
/// that every media file is still on disk (a purge may have removed a file
/// that already existed; it is copied again), the post, its media
/// references and the audit row.
async fn write_markdown_post(
    parts: &ImportParts<'_>,
    actor: &User,
    dir: &Path,
    meta: &Meta,
    stored: &StoredImport,
    created: &mut Vec<String>,
) -> Result<i64, ServiceError> {
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    for (path, file, checked) in &stored.images {
        media::upsert(&mut tx, file, checked, path, actor).await?;
    }
    confirm_hook(&parts.media_dir);
    let (media_dir, files_dir) = (parts.media_dir.clone(), dir.join(FILES));
    let images = stored.images.clone();
    let recopied = blocking(move || -> Result<Vec<String>, ServiceError> {
        let mut again = Vec::new();
        for (path, file, checked) in &images {
            if media_dir.join(&file.path).symlink_metadata().is_err() {
                // Waits for the image work slot inside the write
                // transaction: rare (a purge removed a file that already
                // existed), and the media job never holds the slot across a
                // database call, so the wait is one image's work at most.
                let _work = staging::image_work_permit_blocking()?;
                let copy = media::store_file(&media_dir, &files_dir.join(path), checked.format)?;
                if copy.created_file {
                    again.push(copy.path);
                }
            }
        }
        Ok(again)
    })
    .await?;
    created.extend(recopied?);

    let fields = &stored.fields;
    let tags: Vec<&str> = fields.tags.iter().map(String::as_str).collect();
    let published_at = fields.published_at.map(db::timestamp);
    let source = format!("{}:{}", meta.name, meta.entry.as_deref().unwrap_or(""));
    let post_id = posts::create_imported(
        &mut tx,
        actor,
        &Imported {
            title: &fields.title,
            summary: &fields.summary,
            slug: fields.slug.as_deref(),
            tags: &tags,
            content_json: &stored.content_json,
            published_at: published_at.as_deref(),
            import_source: &source,
        },
    )
    .await?;
    media::sync_refs(&mut tx, post_id, &stored.content_json).await?;
    let images_stored = stored.distinct_files();
    posts::audit(
        &mut tx,
        Some(actor.id),
        "post.created",
        post_id,
        json!({
            "kind": "text",
            "import": import_detail(meta, images_stored, stored.missing, stored.external),
        }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(post_id)
}

#[cfg(test)]
type ConfirmHook = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;

#[cfg(test)]
static CONFIRM_HOOK: std::sync::Mutex<Option<ConfirmHook>> = std::sync::Mutex::new(None);

/// Test seam: run inside the confirm transaction, after the media rows.
#[cfg(test)]
fn set_confirm_hook(hook: Option<ConfirmHook>) {
    *CONFIRM_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
}

#[cfg(test)]
static SESSION_HOOK: std::sync::Mutex<Option<ConfirmHook>> = std::sync::Mutex::new(None);

/// Test seam: run first in `new_session`'s blocking work, with the
/// sessions' folder.
#[cfg(test)]
fn set_session_hook(hook: Option<ConfirmHook>) {
    *SESSION_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Does nothing outside unit tests.
fn session_hook(_tmp: &Path) {
    #[cfg(test)]
    {
        let hook = SESSION_HOOK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(_tmp);
        }
    }
}

/// Does nothing outside unit tests.
fn confirm_hook(_media_dir: &Path) {
    #[cfg(test)]
    {
        let hook = CONFIRM_HOOK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(_media_dir);
        }
    }
}

/// Delete session `id` at once (whatever its state). Waits for the upload
/// slot, so a session is never removed while it is being analysed or
/// confirmed.
pub async fn cancel(parts: &ImportParts<'_>, actor: &User, id: &str) -> Result<(), ServiceError> {
    let (tmp, owner, id) = (parts.tmp_dir.clone(), actor.id, id.to_string());
    let permit = staging::upload_permit().await;
    blocking(move || {
        let _permit = permit;
        let (dir, _) = session::load(&tmp, owner, &id, jiff::Timestamp::now())?;
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("cannot remove {}", dir.display()))?;
        Ok(())
    })
    .await?
}

/// The unfinished (analysed, not confirmed, not expired) sessions of
/// `actor`, newest first.
pub async fn open_sessions(
    parts: &ImportParts<'_>,
    actor: &User,
) -> Result<Vec<SessionSummary>, ServiceError> {
    let (tmp, owner, now) = (parts.tmp_dir.clone(), actor.id, jiff::Timestamp::now());
    blocking(move || {
        let mut out: Vec<SessionSummary> = session::list(&tmp)
            .into_iter()
            .filter_map(|(id, dir)| {
                let meta = session::read_meta(&dir).ok()?;
                (meta.owner == owner && meta.state == State::Open && !meta.expired(now)).then_some(
                    SessionSummary {
                        id,
                        name: meta.name,
                        kind: meta.kind,
                        entry: meta.entry,
                        created_at: meta.created_at,
                    },
                )
            })
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out
    })
    .await
}

/// Remove the sessions in `tmp_dir` past their lifetime at `now` (by
/// `meta.json`'s creation time; without a readable one by the folder's
/// modification time). Returns how many were removed.
pub async fn sweep(tmp_dir: &Path, now: jiff::Timestamp) -> u64 {
    let tmp = tmp_dir.to_path_buf();
    match tokio::task::spawn_blocking(move || session::sweep(&tmp, now)).await {
        Ok(n) => n,
        Err(err) => {
            tracing::warn!(error = %err, "sweeping import sessions failed");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct NoPages;

    impl ClearPages for NoPages {
        fn clear_pages(&self) {}
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    /// The confirm hook is global: tests that set it run one at a time.
    static HOOK_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn setup(root: &Path) -> (Db, User) {
        let db = crate::db::open(&root.join("db.sqlite"), &root.join("b"))
            .await
            .unwrap();
        let uid = repo::users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let actor = repo::users::find_by_id(&db.read, uid)
            .await
            .unwrap()
            .unwrap();
        (db, actor)
    }

    fn parts_of<'a>(db: &'a Db, root: &Path) -> ImportParts<'a> {
        ImportParts {
            db,
            tmp_dir: root.join("tmp"),
            media_dir: root.join("media"),
            pages_dir: root.join("pages"),
            pages: &NoPages,
            site_tz: jiff::tz::TimeZone::UTC,
        }
    }

    /// A Markdown session using one image, `a.png` (added after the upload).
    async fn session_with_image(parts: &ImportParts<'_>, actor: &User) -> String {
        let permit = staging::upload_permit().await;
        let (session, permit) = new_session(parts, actor, permit).await.unwrap();
        let path = session.upload_path("p.md").unwrap();
        std::fs::write(&path, b"![](a.png)\n").unwrap();
        let id = start(
            parts,
            actor,
            permit,
            session,
            UploadFile {
                name: "p.md".into(),
                path,
                size: 11,
                sha256: String::new(),
            },
            Vec::new(),
        )
        .await
        .unwrap();
        let added = added_upload_path(parts, actor, &id, "a.png").await.unwrap();
        std::fs::write(&added, png(3, 3)).unwrap();
        add_files(
            parts,
            actor,
            staging::upload_permit().await,
            &id,
            UploadFile {
                name: "a.png".into(),
                path: added,
                size: 0,
                sha256: String::new(),
            },
        )
        .await
        .unwrap();
        id
    }

    /// Every media file on disk, as `aa/<file>`.
    fn media_files(media_dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for dir in std::fs::read_dir(media_dir).into_iter().flatten().flatten() {
            let name = dir.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            for file in std::fs::read_dir(dir.path()).unwrap().flatten() {
                out.push(format!("{name}/{}", file.file_name().to_string_lossy()));
            }
        }
        out.sort();
        out
    }

    /// A media file that disappears between its store and the commit (a
    /// purge of the last post using the same bytes) is copied again, so
    /// the new post never points at a missing file.
    #[tokio::test]
    async fn confirm_copies_a_media_file_removed_before_the_commit() {
        let _serial = HOOK_TESTS.lock().await;
        let root = tempfile::tempdir().unwrap();
        let (db, actor) = setup(root.path()).await;
        let parts = parts_of(&db, root.path());
        let id = session_with_image(&parts, &actor).await;

        set_confirm_hook(Some(Arc::new(|media_dir: &Path| {
            for path in media_files(media_dir) {
                std::fs::remove_file(media_dir.join(path)).unwrap();
            }
        })));
        let created = confirm(
            &parts,
            &actor,
            staging::upload_permit().await,
            &id,
            Locale::En,
        )
        .await;
        set_confirm_hook(None);
        let created = created.unwrap();
        assert_eq!(created.images_stored, 1);
        let path: String = sqlx::query_scalar("SELECT path FROM media")
            .fetch_one(&db.read)
            .await
            .unwrap();
        assert!(
            parts.media_dir.join(&path).is_file(),
            "{path} was not copied again"
        );
    }

    /// A client that goes away during a confirm does not stop it: the
    /// draft is created, the session marked, the slot kept to the end,
    /// and no media file is left without its row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_confirm_still_finishes() {
        use std::sync::{Mutex, mpsc};

        let _serial = HOOK_TESTS.lock().await;
        let root = tempfile::tempdir().unwrap();
        let (db, actor) = setup(root.path()).await;
        let id = session_with_image(&parts_of(&db, root.path()), &actor).await;

        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, release_rx) = (Mutex::new(started_tx), Mutex::new(release_rx));
        set_confirm_hook(Some(Arc::new(move |_: &Path| {
            started_tx.lock().unwrap().send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        })));
        let request = tokio::spawn({
            let (db, actor, id) = (db.clone(), actor.clone(), id.clone());
            let root = root.path().to_path_buf();
            async move {
                let permit = staging::upload_permit().await;
                confirm(&parts_of(&db, &root), &actor, permit, &id, Locale::En).await
            }
        });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        request.abort();
        release_tx.send(()).unwrap();
        let _ = request.await;
        // The slot comes back once the confirm has ended.
        let permit =
            tokio::time::timeout(std::time::Duration::from_secs(10), staging::upload_permit())
                .await;
        set_confirm_hook(None);
        drop(permit.expect("the confirm never released the slot"));

        let parts = parts_of(&db, root.path());
        let created = match report(&parts, &actor, &id).await.unwrap() {
            ReportState::Confirmed(created) => created,
            ReportState::Open(_) => panic!("the dropped confirm left the session open"),
        };
        crate::services::posts::get(&db, &actor, created.post_id)
            .await
            .unwrap();
        let rows: Vec<String> = sqlx::query_scalar("SELECT path FROM media ORDER BY path")
            .fetch_all(&db.read)
            .await
            .unwrap();
        assert_eq!(media_files(&parts.media_dir), rows);
        assert_eq!(rows.len(), 1);
    }

    /// A request dropped while `new_session` removes the user's old
    /// sessions does not free the slot before that work ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_new_session_keeps_the_slot_until_its_cleanup_ends() {
        use std::sync::{Mutex, mpsc};

        let _serial = HOOK_TESTS.lock().await;
        let root = tempfile::tempdir().unwrap();
        let (db, actor) = setup(root.path()).await;
        let tmp = root.path().join("tmp");

        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, release_rx) = (Mutex::new(started_tx), Mutex::new(release_rx));
        let ours = tmp.clone();
        set_session_hook(Some(Arc::new(move |dir: &Path| {
            if dir == ours {
                started_tx.lock().unwrap().send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
        })));
        let request = tokio::spawn({
            let (db, actor) = (db.clone(), actor.clone());
            let root = root.path().to_path_buf();
            async move {
                let permit = staging::upload_permit().await;
                new_session(&parts_of(&db, &root), &actor, permit)
                    .await
                    .map(|(session, _permit)| session.id)
            }
        });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        request.abort();
        let _ = request.await;
        let held = staging::try_upload_permit().is_none();
        release_tx.send(()).unwrap();
        let permit =
            tokio::time::timeout(std::time::Duration::from_secs(10), staging::upload_permit())
                .await;
        set_session_hook(None);
        drop(permit.expect("new_session never released the slot"));
        assert!(held, "the slot was freed while the cleanup was running");
    }
}
