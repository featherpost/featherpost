//! Finding the block, and what its keys say.

use serde::{Deserialize, Serialize};

use super::toml::parse_toml;
use super::yaml::parse_yaml;
use super::{Entry, FRONT_MATTER_MAX, SUMMARY_MAX_CHARS, TAGS_MAX};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Yaml,
    Toml,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Warning {
    /// An opening `---`/`+++` without a closing line: the text is all
    /// Markdown.
    Unterminated,
    /// Longer than [`FRONT_MATTER_MAX`]: removed from the body, not read.
    TooLarge,
    /// Lines (YAML) or the whole block (TOML) that could not be read.
    Malformed,
    /// The summary was cut to [`SUMMARY_MAX_CHARS`].
    SummaryCut,
    /// More than [`TAGS_MAX`] tag names.
    TagsCut,
}

/// What the front matter says. Values are raw text (trimmed; the title and
/// summary on one line): checking the slug, the title length and parsing
/// the date are left to the import service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontMatter {
    /// `None` when the file has no front matter.
    pub format: Option<Format>,
    pub title: Option<String>,
    pub slug: Option<String>,
    /// From `tags` then `categories`, without duplicates (ignoring case).
    pub tags: Vec<String>,
    /// From `summary`, else `description`, else `excerpt`.
    pub summary: Option<String>,
    pub date: Option<String>,
    /// Keys whose value is used, as written, in file order.
    pub used: Vec<String>,
    /// Keys not used (unknown keys, nested maps, anchors, aliases, tags,
    /// unreadable values, lower-priority summary keys), as written.
    pub ignored: Vec<String>,
    pub warnings: Vec<Warning>,
}

/// Cut the front matter off the start of `text` (after a BOM). Returns what
/// it says and the Markdown that follows it.
pub fn split(text: &str) -> (FrontMatter, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut fm = FrontMatter::default();
    let (first, mut pos) = next_line(text, 0);
    let format = match first.trim_end() {
        "---" => Format::Yaml,
        "+++" => Format::Toml,
        _ => return (fm, text),
    };
    let start = pos;
    if format == Format::Yaml && next_line(text, start).0.trim().is_empty() {
        // `---` then a blank line is a thematic break, not front matter.
        return (fm, text);
    }
    let end = loop {
        if pos >= text.len() {
            fm.warnings.push(Warning::Unterminated);
            return (fm, text);
        }
        let (line, next) = next_line(text, pos);
        let line = line.trim_end();
        let closes = match format {
            Format::Yaml => line == "---" || line == "...",
            Format::Toml => line == "+++",
        };
        if closes {
            break (pos, next);
        }
        pos = next;
    };
    fm.format = Some(format);
    let body = &text[start..end.0];
    let rest = &text[end.1..];
    if body.len() > FRONT_MATTER_MAX {
        fm.warnings.push(Warning::TooLarge);
        return (fm, rest);
    }
    let mut malformed = false;
    let entries = match format {
        Format::Yaml => parse_yaml(body, &mut malformed),
        Format::Toml => parse_toml(body, &mut malformed),
    };
    if malformed {
        fm.warnings.push(Warning::Malformed);
    }
    apply(&mut fm, entries);
    (fm, rest)
}

/// The line starting at `pos` (without its `\n`) and where the next starts.
fn next_line(text: &str, pos: usize) -> (&str, usize) {
    match text[pos..].find('\n') {
        Some(i) => (&text[pos..pos + i], pos + i + 1),
        None => (&text[pos..], text.len()),
    }
}

fn apply(fm: &mut FrontMatter, entries: Vec<(String, Entry)>) {
    let lower = |k: &str| k.to_ascii_lowercase();
    let usable = |e: &Entry| matches!(e, Entry::Str(s) if !s.trim().is_empty());
    let summary_key = ["summary", "description", "excerpt"]
        .into_iter()
        .find(|want| entries.iter().any(|(k, e)| lower(k) == *want && usable(e)));
    let mut seen = std::collections::HashSet::new();
    let mut tags = Vec::new();
    for (key, entry) in entries {
        let name = lower(&key);
        if !seen.insert(name.clone()) {
            continue;
        }
        let used = match (name.as_str(), entry) {
            ("title", Entry::Str(s)) if !s.trim().is_empty() => {
                fm.title = Some(one_line(&s));
                true
            }
            ("slug", Entry::Str(s)) if !s.trim().is_empty() => {
                fm.slug = Some(s.trim().to_string());
                true
            }
            ("date", Entry::Str(s)) if !s.trim().is_empty() => {
                fm.date = Some(s.trim().to_string());
                true
            }
            ("tags" | "categories", Entry::Str(s)) => {
                tags.extend(s.split(',').map(str::to_string));
                true
            }
            ("tags" | "categories", Entry::List(items)) => {
                tags.extend(items);
                true
            }
            (k, Entry::Str(s)) if Some(k) == summary_key => {
                let (cut, was_cut) = cut_words(&s, SUMMARY_MAX_CHARS);
                if was_cut {
                    fm.warnings.push(Warning::SummaryCut);
                }
                fm.summary = Some(cut);
                true
            }
            _ => false,
        };
        if used {
            fm.used.push(key);
        } else {
            fm.ignored.push(key);
        }
    }
    let mut seen = std::collections::HashSet::new();
    for tag in tags {
        let tag = one_line(&tag);
        if tag.is_empty() || !seen.insert(tag.to_lowercase()) {
            continue;
        }
        if fm.tags.len() == TAGS_MAX {
            fm.warnings.push(Warning::TagsCut);
            break;
        }
        fm.tags.push(tag);
    }
}

/// Whitespace runs (newlines included) become one space; trimmed.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `s` on one line, cut at a word boundary to `max` characters (a single
/// longer word is cut inside); whether anything was cut.
fn cut_words(s: &str, max: usize) -> (String, bool) {
    let mut out = String::new();
    let mut chars = 0;
    for word in s.split_whitespace() {
        let len = word.chars().count();
        let sep = usize::from(chars > 0);
        if chars + sep + len > max {
            if chars == 0 {
                out = word.chars().take(max).collect();
            }
            return (out, true);
        }
        if sep == 1 {
            out.push(' ');
        }
        out.push_str(word);
        chars += sep + len;
    }
    (out, false)
}
