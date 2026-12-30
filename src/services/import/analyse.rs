//! The analysis of an upload into its report and the draft fields: front
//! matter, dates, capped lists, Markdown and HTML entries. Blocking code:
//! called on blocking threads.

use std::collections::HashSet;
use std::path::Path;

use anyhow::Context;
use unicode_normalization::UnicodeNormalization;

use crate::render::front_matter::{FrontMatter, Warning};
use crate::render::markdown::Converted;
use crate::services::html_posts;
use crate::services::posts::{MAX_TAG_CHARS, MAX_TITLE_CHARS};
use crate::services::{ServiceError, staging};

use super::entry::{is_markdown, stem};
use super::images::{PLACEHOLDER_URL, convert_with, prepare};
use super::resolve::{folder, has_scheme, is_http, normalize, percent_decode};
use super::session::Meta;
use super::{
    Counts, FrontMatterReport, HtmlReport, Kind, LIST_MAX, Report, Target, Truncated, html_refs,
};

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
    /// The title came from front matter or a leading h1, not the file name.
    pub title_stated: bool,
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
    let stated = converted
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let title = stated.map_or_else(|| stem(upload_name), str::to_string);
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
        title_stated: stated.is_some(),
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

/// Warnings about values the About page does not take.
const POST_ONLY_WARNINGS: &[&str] = &[
    "import.warn_tag_cut",
    "import.warn_date_future",
    "import.warn_date_invalid",
];

/// The front matter as `target` uses it: the About page takes no slug, tags
/// or date, so those keys count as ignored.
fn front_for(target: Target, front: &FrontMatter) -> FrontMatter {
    let mut front = front.clone();
    if target == Target::About {
        let (ignored, used) = std::mem::take(&mut front.used)
            .into_iter()
            .partition(|key| {
                ["slug", "tags", "categories", "date"].contains(&key.to_ascii_lowercase().as_str())
            });
        front.used = used;
        // First, so a long list of unknown keys cannot cut them off.
        front.ignored = [ignored, front.ignored].concat();
        front
            .warnings
            .retain(|warning| *warning != Warning::TagsCut);
        front.slug = None;
    }
    front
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
        target: meta.target,
        change: None,
        kind: meta.kind.unwrap_or(Kind::Markdown),
        size_bytes: meta.size,
        file_count: meta.file_count,
        entry: entry.clone(),
        // Not capped: the select must offer every file `set_entry` takes
        // (at most the zip's 2 000 entries).
        candidates: meta.candidates.clone(),
        several_entries,
        title: None,
        title_stated: false,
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
    let prepared = prepare(dir, &unpacked.files, entry, meta.target)?;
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
    let front = front_for(meta.target, &converted.front);
    warnings.extend(fields.warnings);
    if meta.target == Target::About {
        warnings.retain(|key| !POST_ONLY_WARNINGS.contains(&key.as_str()));
    }
    let rows = prepared.rows();
    let skipped = merged(&unpacked.skipped, &meta.client_skipped);
    report.counts = Counts::of(&rows, skipped.len());
    report.title = Some(fields.title);
    report.title_stated = fields.title_stated;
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
    report.front = front_report(&front, &mut truncated);
    report.gps = cap(prepared.gps.clone(), &mut truncated.gps);
    report.warnings = warnings;
    report.truncated = truncated;
    Ok(Analysis {
        report,
        front_slug: front.slug,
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
