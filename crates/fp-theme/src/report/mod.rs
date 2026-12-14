//! The check report of `fpost theme check` and `fpost-theme check`: decide
//! what the input is, walk and pack a folder (or read a zip), run
//! [`check_zip`] on the bytes, and format the verdict as text or JSON.
//!
//! A folder is checked as the zip [`pack_bytes`] makes of it, so the
//! verdict is the upload's own. The check stops at the first error, like
//! the upload; warnings (accepted by the upload) are collected in full.
//! Nothing here prints or writes: the binaries print [`Report::to_text`]
//! or [`Report::to_json`] and exit with [`Report::exit_code`].

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use serde_json::{Value, json};

use crate::archive::{self, ArchiveError};
use crate::check::{CheckedZip, THEME_ZIP_LIMITS, THEME_ZIP_MAX, ZipCheckError, check_zip};
use crate::folder::{self, FolderError};
use crate::pack::pack_bytes;
use crate::theme::{CONTRACT_VERSION, ThemeLoadError, manifest_summary};

/// Version of the JSON shape of [`Report::to_json`].
const FORMAT: u32 = 1;

/// Languages and brandings every sample page is rendered in.
const LANGUAGES: usize = 2;
const BRANDINGS: usize = 2;

/// The `zip_near_limit` warning fires above this many bytes (80 % of
/// [`THEME_ZIP_MAX`], 16 MiB).
const NEAR_LIMIT: usize = THEME_ZIP_MAX / 5 * 4;

/// Longest source line the text report prints, in characters.
const MAX_SOURCE_CHARS: usize = 160;

const MIB: u64 = 1024 * 1024;

/// What to check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A theme folder: walked, packed in memory, then checked as that zip.
    Folder(PathBuf),
    /// A theme zip, checked as uploaded.
    Zip(PathBuf),
}

/// The input cannot be checked at all (a usage or I/O problem, not a
/// verdict on the theme).
#[derive(Debug, thiserror::Error)]
pub enum InputError {
    /// Nothing at this path.
    #[error("{0}: no such file or folder")]
    Missing(String),
    /// Neither a folder nor a file ending in `.zip`.
    #[error("{0}: not a .zip file or a folder")]
    NotZipOrFolder(String),
    /// It exists but could not be read; the message names the path.
    #[error("{0}")]
    Unreadable(String),
}

impl Input {
    /// A folder, or a file whose extension is `zip` (any case).
    pub fn from_path(path: &Path) -> Result<Input, InputError> {
        let shown = path.display().to_string();
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(InputError::Missing(shown));
            }
            Err(err) => {
                return Err(InputError::Unreadable(format!(
                    "cannot read {shown}: {err}"
                )));
            }
        };
        let zip = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        if meta.is_dir() {
            Ok(Input::Folder(path.to_path_buf()))
        } else if meta.is_file() && zip {
            Ok(Input::Zip(path.to_path_buf()))
        } else {
            Err(InputError::NotZipOrFolder(shown))
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Input::Folder(_) => "folder",
            Input::Zip(_) => "zip",
        }
    }
}

/// An error or a warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Stable code: [`ZipCheckError::code`] for an error; `no_screenshot`,
    /// `no_license`, `no_readme`, `missing_string` or `zip_near_limit` for
    /// a warning.
    pub code: &'static str,
    /// Path inside the theme.
    pub path: Option<String>,
    /// 1-based line in `path`.
    pub line: Option<u32>,
    /// English message, without the path.
    pub message: String,
    /// The sample render that failed: `<label>, <lang>[, options: …]`.
    pub sample: Option<String>,
    /// Up to 5 lines of `path` around `line` (number, text), when the file
    /// is UTF-8 text.
    pub excerpt: Option<Vec<(u32, String)>>,
}

impl Finding {
    fn warning(code: &'static str, path: Option<&str>, message: String) -> Self {
        Finding {
            code,
            path: path.map(str::to_string),
            line: None,
            message,
            sample: None,
            excerpt: None,
        }
    }
}

/// What the manifest says, once it parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeSummary {
    pub name: String,
    pub version: String,
    /// The theme contract (`featherpost = "…"`).
    pub contract: &'static str,
    /// Number of declared options.
    pub options: usize,
}

/// Counts, `None` when unknown (for example, a file that is not a zip).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// Files the zip holds.
    pub files: Option<usize>,
    /// Their total size.
    pub unpacked_bytes: Option<u64>,
    /// Size of the zip (as packed, for a folder).
    pub zip_bytes: Option<u64>,
    /// Sample pages rendered, once every render passed.
    pub sample_pages: Option<usize>,
    /// Option sets each page was rendered with, once every render passed.
    pub option_sets: Option<usize>,
}

impl Stats {
    /// Renders the check made: pages × option sets × 2 languages × 2
    /// brandings, once every render passed.
    pub fn sample_renders(&self) -> Option<usize> {
        Some(self.sample_pages? * self.option_sets? * LANGUAGES * BRANDINGS)
    }
}

/// The verdict on one input.
#[derive(Debug)]
pub struct Report {
    /// The input as the user named it.
    pub input: String,
    /// `folder` or `zip`.
    pub kind: &'static str,
    /// `None` until the manifest parsed.
    pub theme: Option<ThemeSummary>,
    pub stats: Stats,
    /// The first problem; the upload would refuse the theme for it.
    pub error: Option<Finding>,
    pub warnings: Vec<Finding>,
    /// What the folder walk skipped (empty for a zip).
    pub skipped: Vec<String>,
    /// The checked theme, when it passed.
    pub checked: Option<CheckedZip>,
    /// The zip that was checked (packed in memory for a folder), when one
    /// was made or read.
    pub zip: Option<Vec<u8>>,
}

/// Check `input` exactly as an upload of it would be checked. `label` is
/// how the report names the input. `Err` only when the input cannot be
/// read; a refused theme is an `Ok` report with an error.
pub fn check_path(input: &Input, label: &str) -> Result<Report, InputError> {
    let mut report = Report {
        input: label.to_string(),
        kind: input.kind(),
        theme: None,
        stats: Stats::default(),
        error: None,
        warnings: Vec::new(),
        skipped: Vec::new(),
        checked: None,
        zip: None,
    };
    let zip = match input {
        Input::Folder(dir) => match folder::walk(dir) {
            Ok(walked) => {
                report.skipped = walked.skipped;
                pack_bytes(&walked.files)
            }
            Err(FolderError::Io(message)) => return Err(InputError::Unreadable(message)),
            Err(FolderError::Refused(err)) => {
                report.error = Some(archive_finding(&err));
                return Ok(report);
            }
        },
        Input::Zip(path) => {
            let unreadable =
                |err: std::io::Error| InputError::Unreadable(format!("cannot read {label}: {err}"));
            let size = fs::metadata(path).map_err(unreadable)?.len();
            if size > THEME_ZIP_MAX as u64 {
                report.stats.zip_bytes = Some(size);
                report.error = Some(zip_check_finding(&ZipCheckError::TooLarge, None));
                return Ok(report);
            }
            let zip = folder::read_at_most(path, THEME_ZIP_MAX as u64).map_err(unreadable)?;
            if zip.len() > THEME_ZIP_MAX {
                // It grew since its metadata was read.
                report.stats.zip_bytes = Some(zip.len() as u64);
                report.error = Some(zip_check_finding(&ZipCheckError::TooLarge, None));
                return Ok(report);
            }
            zip
        }
    };
    report.stats.zip_bytes = Some(zip.len() as u64);

    match check_zip(&zip) {
        Ok(checked) => {
            let theme = &checked.theme;
            report.theme = Some(ThemeSummary {
                name: theme.name().to_string(),
                version: theme.version().to_string(),
                contract: CONTRACT_VERSION,
                options: theme.options().len(),
            });
            report.stats.sample_pages = Some(theme.sample_pages().len());
            report.stats.option_sets = Some(theme.sample_option_sets().len());
            count_files(&mut report.stats, &checked.files);
            report.warnings = file_warnings(&checked.files);
            for (language, key) in theme.missing_strings() {
                report.warnings.push(Finding::warning(
                    "missing_string",
                    Some(&format!("locales/{language}.toml")),
                    format!("no string {key:?}; the page shows the key instead"),
                ));
            }
            for template in theme.templates_without_head_end() {
                report.warnings.push(Finding::warning(
                    "no_head_end",
                    Some(&format!("templates/{template}")),
                    format!(
                        "no </head> in {template}; the blog's fonts cannot be added to this page"
                    ),
                ));
            }
            report.checked = Some(checked);
        }
        Err(err) => {
            // The theme's files as the check saw them (a shared top folder
            // stripped), for the summary, the warnings and the excerpt. A
            // theme refusal means the zip unzipped inside `check_zip`, so
            // it unzips again.
            let files: Option<Vec<(String, Bytes)>> = match err {
                ZipCheckError::Theme(_) => archive::read_zip(&zip, &THEME_ZIP_LIMITS)
                    .ok()
                    .map(|entries| entries.into_iter().map(|e| (e.path, e.bytes)).collect()),
                _ => None,
            };
            if let Some(files) = &files {
                report.theme =
                    manifest_summary(files).map(|(name, version, options)| ThemeSummary {
                        name,
                        version,
                        contract: CONTRACT_VERSION,
                        options,
                    });
                count_files(&mut report.stats, files);
                report.warnings = file_warnings(files);
            }
            report.error = Some(zip_check_finding(&err, files.as_deref()));
        }
    }
    if zip.len() > NEAR_LIMIT {
        report.warnings.push(Finding::warning(
            "zip_near_limit",
            None,
            format!(
                "the zip is {}, close to the {} MiB limit",
                size(zip.len() as u64),
                THEME_ZIP_MAX as u64 / MIB
            ),
        ));
    }
    report.zip = Some(zip);
    Ok(report)
}

fn count_files(stats: &mut Stats, files: &[(String, Bytes)]) {
    stats.files = Some(files.len());
    stats.unpacked_bytes = Some(files.iter().map(|(_, b)| b.len() as u64).sum());
}

/// The codes of the warnings a theme the upload accepted still has, each
/// once, as the report lists them: `no_screenshot`, `no_license`,
/// `no_readme`, `missing_string`, `no_head_end`. For the admin, which shows
/// them after the install (the zip's size warning is left out).
pub fn upload_warnings(checked: &CheckedZip) -> Vec<&'static str> {
    let mut codes: Vec<&'static str> = file_warnings(&checked.files)
        .iter()
        .map(|w| w.code)
        .collect();
    if !checked.theme.missing_strings().is_empty() {
        codes.push("missing_string");
    }
    if !checked.theme.templates_without_head_end().is_empty() {
        codes.push("no_head_end");
    }
    codes
}

/// The warnings that depend only on which files the theme has.
fn file_warnings(files: &[(String, Bytes)]) -> Vec<Finding> {
    let has = |path: &str| files.iter().any(|(p, _)| p == path);
    let top_level = |prefix: &str| {
        files
            .iter()
            .any(|(p, _)| !p.contains('/') && p.starts_with(prefix))
    };
    let mut warnings = Vec::new();
    if !has("assets/screenshot.png") {
        warnings.push(Finding::warning(
            "no_screenshot",
            Some("assets/screenshot.png"),
            "no screenshot; the theme's card in the admin shows no picture".into(),
        ));
    }
    if !top_level("LICENSE") {
        warnings.push(Finding::warning(
            "no_license",
            Some("LICENSE"),
            "no LICENSE file; others cannot tell how they may use the theme".into(),
        ));
    }
    if !top_level("README") {
        warnings.push(Finding::warning(
            "no_readme",
            Some("README.md"),
            "no README file; describe the theme and its options".into(),
        ));
    }
    warnings
}

/// An archive refusal: its code, its path and its English message without
/// the path.
fn archive_finding(err: &ArchiveError) -> Finding {
    let display = err.to_string();
    let message = match err.path() {
        Some(path) => display
            .strip_suffix(&format!(": {path}"))
            .unwrap_or(&display)
            .to_string(),
        None => display,
    };
    Finding {
        code: err.code(),
        path: err.path().map(str::to_string),
        line: None,
        message,
        sample: None,
        excerpt: None,
    }
}

fn zip_check_finding(err: &ZipCheckError, files: Option<&[(String, Bytes)]>) -> Finding {
    match err {
        ZipCheckError::TooLarge => Finding {
            code: err.code(),
            path: None,
            line: None,
            message: err.to_string(),
            sample: None,
            excerpt: None,
        },
        ZipCheckError::Archive(archive) => archive_finding(archive),
        ZipCheckError::Theme(theme) => theme_finding(err.code(), theme, files),
    }
}

fn theme_finding(
    code: &'static str,
    err: &ThemeLoadError,
    files: Option<&[(String, Bytes)]>,
) -> Finding {
    let excerpt = match (&err.path, err.line, files) {
        (Some(path), Some(line), Some(files)) => files
            .iter()
            .find(|(p, _)| p == path)
            .and_then(|(_, bytes)| excerpt(bytes, line)),
        _ => None,
    };
    Finding {
        code,
        path: err.path.clone(),
        line: err.line,
        message: err.message.clone(),
        sample: err.sample.clone(),
        excerpt,
    }
}

/// The lines `line - 2` to `line + 2` of a UTF-8 file.
fn excerpt(bytes: &[u8], line: u32) -> Option<Vec<(u32, String)>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let first = line.saturating_sub(2).max(1);
    let lines: Vec<(u32, String)> = text
        .lines()
        .zip(1u32..)
        .filter(|(_, n)| (first..=line.saturating_add(2)).contains(n))
        .map(|(text, n)| (n, text.to_string()))
        .collect();
    lines.iter().any(|(n, _)| *n == line).then_some(lines)
}

/// `812 B`, `61.4 KiB`, `17.2 MiB`.
fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}

/// `1 option`, `2 options`.
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A source line for the text report: line end removed, at most
/// [`MAX_SOURCE_CHARS`] characters, and every control character but tab
/// (ESC included) shown as `?`, so a theme file cannot send escape
/// sequences to the terminal.
fn source_line(text: &str) -> String {
    text.trim_end()
        .chars()
        .take(MAX_SOURCE_CHARS)
        .map(|c| if c.is_control() && c != '\t' { '?' } else { c })
        .collect()
}

/// A skipped folder is listed as `x/ (N files)` in text and as `x/` in
/// JSON.
fn skipped_name(entry: &str) -> &str {
    match entry.rsplit_once(" (") {
        Some((name, _)) if name.ends_with('/') => name,
        _ => entry,
    }
}

/// Write `report` to `out` as the binaries print it: [`Report::to_text`],
/// or [`Report::to_json`] pretty-printed with a trailing newline, then
/// flush. A reader that went away (`BrokenPipe`, as with `| head -1`) is
/// not an error: the verdict's exit code still stands.
pub fn write_report(out: &mut impl Write, report: &Report, json: bool) -> std::io::Result<()> {
    let text = if json {
        let mut text =
            serde_json::to_string_pretty(&report.to_json()).map_err(std::io::Error::other)?;
        text.push('\n');
        text
    } else {
        report.to_text()
    };
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

impl Report {
    /// The theme passes: the upload would accept it.
    pub fn ok(&self) -> bool {
        self.error.is_none()
    }

    /// `0` when the theme passes (with `strict`, only without warnings),
    /// `1` otherwise.
    pub fn exit_code(&self, strict: bool) -> u8 {
        if !self.ok() || (strict && !self.warnings.is_empty()) {
            1
        } else {
            0
        }
    }

    /// The human report, compiler style (`error: <path>:<line>: …`), one
    /// line per item, ending in a newline.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let mut line = |text: String| {
            out.push_str(&text);
            out.push('\n');
        };
        line(format!("Checking {} ({})", self.input, self.kind));
        if let Some(theme) = &self.theme {
            line(format!(
                "  theme     {} {}, contract {}, {}",
                theme.name,
                theme.version,
                theme.contract,
                count(theme.options, "option", "options")
            ));
        }
        if let (Some(files), Some(unpacked)) = (self.stats.files, self.stats.unpacked_bytes) {
            line(format!(
                "  files     {files}, {} unpacked (limits: {} files, {} MiB)",
                size(unpacked),
                THEME_ZIP_LIMITS.max_entries,
                THEME_ZIP_LIMITS.max_total_bytes / MIB
            ));
        }
        if let Some(zip) = self.stats.zip_bytes {
            line(format!(
                "  zip       {} (limit {} MiB)",
                size(zip),
                THEME_ZIP_MAX as u64 / MIB
            ));
        }
        if let (Some(pages), Some(sets), Some(renders)) = (
            self.stats.sample_pages,
            self.stats.option_sets,
            self.stats.sample_renders(),
        ) {
            line(format!(
                "  samples   {} x {} x {LANGUAGES} languages x {BRANDINGS} brandings = {renders} renders",
                count(pages, "page", "pages"),
                count(sets, "option set", "option sets"),
            ));
        }
        if let Some(error) = &self.error {
            let at = match (&error.path, error.line) {
                (Some(path), Some(n)) => format!("{path}:{n}: "),
                (Some(path), None) => format!("{path}: "),
                _ => String::new(),
            };
            line(format!("error: {at}{}", error.message));
            let source = error.line.and_then(|n| {
                error
                    .excerpt
                    .as_ref()?
                    .iter()
                    .find(|(at, _)| *at == n)
                    .map(|(at, text)| (*at, text))
            });
            if let Some((n, text)) = source {
                line(format!("{n:>5} | {}", source_line(text)));
            }
            if let Some(sample) = &error.sample {
                let (head, options) = match sample.split_once(", options: ") {
                    Some((head, options)) => (head, format!(", options: {options}")),
                    None => (sample.as_str(), String::new()),
                };
                let (label, language) = head.rsplit_once(", ").unwrap_or((head, ""));
                line(format!("  in sample \"{label}\" ({language}{options})"));
            }
        }
        for warning in &self.warnings {
            let at = warning
                .path
                .as_ref()
                .map(|p| format!("{p}: "))
                .unwrap_or_default();
            line(format!("warning: {at}{}", warning.message));
        }
        if !self.skipped.is_empty() {
            line(format!("skipped: {}", self.skipped.join(", ")));
        }
        if self.ok() {
            let warnings = match self.warnings.len() {
                0 => String::new(),
                n => format!(" ({})", count(n, "warning", "warnings")),
            };
            line(format!("OK: the admin will accept this theme{warnings}"));
        } else {
            line("FAILED: the admin would refuse this theme".to_string());
        }
        out
    }

    /// The report as one JSON object (`"format": 1`). Absent values are
    /// `null`, never left out.
    pub fn to_json(&self) -> Value {
        let theme = self.theme.as_ref().map(|t| {
            json!({
                "name": t.name,
                "version": t.version,
                "contract": t.contract,
                "options": t.options,
            })
        });
        let errors: Vec<Value> = self
            .error
            .iter()
            .map(|e| {
                json!({
                    "code": e.code,
                    "path": e.path,
                    "line": e.line,
                    "message": e.message,
                    "sample": e.sample,
                })
            })
            .collect();
        let warnings: Vec<Value> = self
            .warnings
            .iter()
            .map(|w| json!({ "code": w.code, "path": w.path, "message": w.message }))
            .collect();
        let skipped: Vec<&str> = self.skipped.iter().map(|s| skipped_name(s)).collect();
        json!({
            "format": FORMAT,
            "input": self.input,
            "kind": self.kind,
            "ok": self.ok(),
            "theme": theme,
            "stats": {
                "files": self.stats.files,
                "unpacked_bytes": self.stats.unpacked_bytes,
                "zip_bytes": self.stats.zip_bytes,
                "sample_renders": self.stats.sample_renders(),
                "limits": {
                    "files": THEME_ZIP_LIMITS.max_entries,
                    "unpacked_bytes": THEME_ZIP_LIMITS.max_total_bytes,
                    "zip_bytes": THEME_ZIP_MAX,
                    "ratio": THEME_ZIP_LIMITS.max_ratio,
                },
            },
            "errors": errors,
            "warnings": warnings,
            "skipped": skipped,
        })
    }
}
