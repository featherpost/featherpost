//! The verdict on one input and how [`check_path`] reaches it: read or
//! pack the zip, run [`check_zip`], and collect the first error and every
//! warning.

use std::fs;

use bytes::Bytes;

use super::output::size;
use super::{BRANDINGS, Input, InputError, LANGUAGES, MIB};
use crate::archive::{self, ArchiveError};
use crate::check::{CheckedZip, THEME_ZIP_LIMITS, THEME_ZIP_MAX, ZipCheckError, check_zip};
use crate::folder::{self, FolderError};
use crate::pack::pack_bytes;
use crate::theme::{CONTRACT_VERSION, ThemeLoadError, manifest_summary};

/// The `zip_near_limit` warning fires above this many bytes (80 % of
/// [`THEME_ZIP_MAX`], 16 MiB).
const NEAR_LIMIT: usize = THEME_ZIP_MAX / 5 * 4;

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
