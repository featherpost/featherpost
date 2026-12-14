//! The report as the binaries print it: text for a person, JSON for a
//! script, and the exit code.

use std::io::Write;

use serde_json::{Value, json};

use super::{BRANDINGS, LANGUAGES, MIB, Report};
use crate::check::{THEME_ZIP_LIMITS, THEME_ZIP_MAX};

/// Version of the JSON shape of [`Report::to_json`].
const FORMAT: u32 = 1;

/// Longest source line the text report prints, in characters.
const MAX_SOURCE_CHARS: usize = 160;

/// `812 B`, `61.4 KiB`, `17.2 MiB`.
pub(super) fn size(bytes: u64) -> String {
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
