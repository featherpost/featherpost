//! Front matter at the very start of a Markdown file: YAML between `---`
//! lines or TOML between `+++` lines, at most [`FRONT_MATTER_MAX`] bytes.

use serde::{Deserialize, Serialize};

/// Largest front matter read, delimiters excluded. A longer block is cut
/// from the body but not read.
pub const FRONT_MATTER_MAX: usize = 16 * 1024;
/// Summaries are cut at a word boundary to this many characters.
pub const SUMMARY_MAX_CHARS: usize = 300;
/// At most this many tag names are kept.
pub const TAGS_MAX: usize = 20;
/// Deepest `[`/`{` nesting given to the TOML parser.
const TOML_MAX_NESTING: usize = 32;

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

/// A front-matter value as far as the keys we read care.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Str(String),
    List(Vec<String>),
    /// No value (`key:`, `~`, `null`).
    Null,
    /// A construct this reader does not handle: named in `ignored`.
    Skipped,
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

// ---- TOML ----

fn parse_toml(src: &str, malformed: &mut bool) -> Vec<(String, Entry)> {
    // The parser recurses on nested arrays and inline tables; refuse deep
    // nesting before it sees it (string contents count too: harmless).
    let (mut depth, mut max) = (0usize, 0usize);
    for b in src.bytes() {
        match b {
            b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let table = match (max <= TOML_MAX_NESTING)
        .then(|| toml::from_str::<toml::Table>(src).ok())
        .flatten()
    {
        Some(t) => t,
        None => {
            *malformed = true;
            return Vec::new();
        }
    };
    table
        .into_iter()
        .map(|(key, value)| {
            let entry = match value {
                toml::Value::Array(items) => items
                    .into_iter()
                    .map(toml_scalar)
                    .collect::<Option<Vec<_>>>()
                    .map_or(Entry::Skipped, Entry::List),
                other => toml_scalar(other).map_or(Entry::Skipped, Entry::Str),
            };
            (key, entry)
        })
        .collect()
}

fn toml_scalar(value: toml::Value) -> Option<String> {
    Some(match value {
        toml::Value::String(s) => s,
        toml::Value::Integer(n) => n.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Datetime(d) => d.to_string(),
        toml::Value::Array(_) | toml::Value::Table(_) => return None,
    })
}

// ---- YAML subset ----
//
// Top-level `key: value` lines only, read line by line in one pass (each
// line is looked at a fixed number of times): plain, single- and
// double-quoted scalars, flow lists `[a, b]`, block lists (`- item`) and
// `|`/`>` block scalars. Nested maps, flow maps, anchors, aliases and tags
// are skipped whole (never expanded) and their key named in `ignored`.

fn parse_yaml(src: &str, malformed: &mut bool) -> Vec<(String, Entry)> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, rest)) = (!indented(line)).then(|| split_key(line)).flatten() else {
            *malformed = true;
            continue;
        };
        // The value's own lines: blank, indented, or (after `key:` alone)
        // `- item` lines at the key's indentation.
        let opens_block = strip_comment(rest).trim().is_empty();
        let start = i;
        while i < lines.len() {
            let l = lines[i];
            if l.trim().is_empty() || indented(l) || (opens_block && is_item(l)) {
                i += 1;
            } else {
                break;
            }
        }
        let mut end = i;
        while end > start && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        out.push((key, value(rest, &lines[start..end])));
    }
    out
}

fn indented(line: &str) -> bool {
    line.starts_with([' ', '\t'])
}

fn is_item(line: &str) -> bool {
    let t = line.trim_start();
    t == "-" || t.starts_with("- ")
}

/// `key` and the text after `key:`.
fn split_key(line: &str) -> Option<(String, &str)> {
    if line.starts_with(['"', '\'']) {
        let (key, rest) = quoted(line)?;
        let rest = rest.trim_start().strip_prefix(':')?;
        return (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some((key, rest));
    }
    if is_item(line) || line.starts_with(['?', '[', '{', '&', '*', '!', '|', '>', '%', '@', '`']) {
        return None;
    }
    let bytes = line.as_bytes();
    let colon = (0..bytes.len())
        .find(|&j| bytes[j] == b':' && matches!(bytes.get(j + 1), None | Some(b' ' | b'\t')))?;
    let key = line[..colon].trim_end();
    (!key.is_empty()).then(|| (key.to_string(), &line[colon + 1..]))
}

/// Cut a ` #` comment (or a value that is only a comment).
fn strip_comment(s: &str) -> &str {
    if s.trim_start().starts_with('#') {
        return "";
    }
    match s.find(" #").or_else(|| s.find("\t#")) {
        Some(i) => &s[..i],
        None => s,
    }
}

fn value(rest: &str, cont: &[&str]) -> Entry {
    let v = rest.trim();
    match v.chars().next() {
        None | Some('#') => block_value(cont),
        Some('&' | '*' | '!' | '{') => Entry::Skipped,
        Some('|' | '>') => block_scalar(v, cont).unwrap_or(Entry::Skipped),
        Some('[') => {
            let text = joined(v, cont);
            flow_list(&text).map_or(Entry::Skipped, Entry::List)
        }
        Some('"' | '\'') => {
            let text = joined(v, cont);
            match quoted(&text) {
                Some((s, after)) if strip_comment(after).trim().is_empty() => Entry::Str(s),
                _ => Entry::Skipped,
            }
        }
        _ => {
            let mut s = strip_comment(v).trim().to_string();
            for line in cont {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                if is_item(line) || t.contains(": ") || t.ends_with(':') {
                    // A map or list under a scalar.
                    return Entry::Skipped;
                }
                s.push(' ');
                s.push_str(strip_comment(t).trim());
            }
            if cont.is_empty() && matches!(s.as_str(), "~" | "null" | "Null" | "NULL") {
                Entry::Null
            } else {
                Entry::Str(s)
            }
        }
    }
}

/// The value's first line and its continuation lines on one line.
fn joined(first: &str, cont: &[&str]) -> String {
    let mut s = first.to_string();
    for line in cont {
        s.push(' ');
        s.push_str(line.trim());
    }
    s
}

/// `key:` alone: nothing, a block list, or something skipped.
fn block_value(cont: &[&str]) -> Entry {
    let mut lines = cont
        .iter()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'));
    let Some(first) = lines.next() else {
        return Entry::Null;
    };
    if !is_item(first) {
        return Entry::Skipped;
    }
    let indent = first.len() - first.trim_start().len();
    let mut items = Vec::new();
    for line in std::iter::once(first).chain(lines) {
        if line.len() - line.trim_start().len() != indent || !is_item(line) {
            return Entry::Skipped;
        }
        let item = line.trim_start()[1..].trim();
        if item.is_empty() {
            continue;
        }
        match list_item(item) {
            Some(s) => items.push(s),
            None => return Entry::Skipped,
        }
    }
    Entry::List(items)
}

/// One list item: a quoted or plain scalar; `None` for anything else.
fn list_item(item: &str) -> Option<String> {
    if item.starts_with(['"', '\'']) {
        let (s, after) = quoted(item)?;
        return strip_comment(after).trim().is_empty().then_some(s);
    }
    if item.starts_with(['[', '{', '&', '*', '!', '|', '>', '-', '?']) {
        return None;
    }
    let s = strip_comment(item).trim();
    (!s.contains(": ") && !s.ends_with(':')).then(|| s.to_string())
}

/// `|` or `>` with optional chomping (`+`/`-`) and indentation (1-9)
/// indicators. Trailing line breaks are dropped whatever the chomping:
/// every value read here is trimmed.
fn block_scalar(header: &str, cont: &[&str]) -> Option<Entry> {
    let folded = header.starts_with('>');
    let (indicators, comment) = header[1..]
        .split_once([' ', '\t'])
        .unwrap_or((&header[1..], ""));
    if !(comment.trim().is_empty() || comment.trim_start().starts_with('#')) {
        return None;
    }
    let mut explicit = None;
    for c in indicators.chars() {
        match c {
            '+' | '-' => {}
            '1'..='9' if explicit.is_none() => explicit = c.to_digit(10).map(|d| d as usize),
            _ => return None,
        }
    }
    let spaces = |l: &str| l.len() - l.trim_start_matches(' ').len();
    let indent = match explicit {
        Some(n) => n,
        None => match cont.iter().find(|l| !l.trim().is_empty()) {
            Some(l) => spaces(l),
            None => return Some(Entry::Str(String::new())),
        },
    };
    let mut out = String::new();
    let mut prev_text = false;
    for line in cont {
        if line.trim().is_empty() {
            out.push('\n');
            prev_text = false;
            continue;
        }
        if spaces(line) < indent {
            return None;
        }
        let text = &line[indent..];
        if folded && prev_text {
            out.push(' ');
        }
        out.push_str(text);
        if !folded {
            out.push('\n');
        }
        prev_text = true;
    }
    Some(Entry::Str(out.trim_end_matches('\n').to_string()))
}

/// `[a, "b", 'c']`; `None` for nested collections or trailing text.
fn flow_list(text: &str) -> Option<Vec<String>> {
    let mut rest = text.strip_prefix('[')?;
    let mut items = Vec::new();
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix(']') {
            return strip_comment(after).trim().is_empty().then_some(items);
        }
        let item;
        if rest.starts_with(['"', '\'']) {
            let (s, after) = quoted(rest)?;
            item = s;
            rest = after.trim_start();
        } else {
            let end = rest.find([',', ']'])?;
            let plain = rest[..end].trim();
            if plain.starts_with(['[', '{', '&', '*', '!']) || plain.contains(": ") {
                return None;
            }
            item = plain.to_string();
            rest = &rest[end..];
        }
        if !item.is_empty() {
            items.push(item);
        }
        if let Some(after) = rest.strip_prefix(',') {
            rest = after;
        } else if !rest.starts_with(']') {
            return None;
        }
    }
}

/// A quoted scalar at the start of `s`, and the text after it.
fn quoted(s: &str) -> Option<(String, &str)> {
    let quote = s.chars().next()?;
    let mut out = String::new();
    let mut chars = s.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '\'' if quote == '\'' => {
                if s[i + 1..].starts_with('\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    return Some((out, &s[i + 1..]));
                }
            }
            '"' if quote == '"' => return Some((out, &s[i + 1..])),
            '\\' if quote == '"' => {
                let (_, e) = chars.next()?;
                let hex = |n: usize, chars: &mut dyn Iterator<Item = (usize, char)>| {
                    let digits: String = chars.take(n).map(|(_, c)| c).collect();
                    (digits.len() == n)
                        .then(|| u32::from_str_radix(&digits, 16).ok())
                        .flatten()
                        .and_then(char::from_u32)
                };
                out.push(match e {
                    'n' => '\n',
                    't' | '\t' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    ' ' => ' ',
                    '"' => '"',
                    '/' => '/',
                    '\\' => '\\',
                    'x' => hex(2, &mut chars)?,
                    'u' => hex(4, &mut chars)?,
                    'U' => hex(8, &mut chars)?,
                    _ => return None,
                });
            }
            _ => out.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(body: &str) -> FrontMatter {
        let text = format!("---\n{body}\n---\nBody\n");
        let (fm, rest) = split(&text);
        assert_eq!(rest, "Body\n", "{fm:?}");
        assert_eq!(fm.format, Some(Format::Yaml));
        fm
    }

    #[test]
    fn yaml_plain_and_quoted_scalars() {
        let fm = yaml(
            "title: Hello world # a comment\n\
             slug: 'it''s: #1'\n\
             summary: \"A: B # not a comment \\\"q\\\" \\u00e9\"\n\
             date: 2024-03-01 10:00",
        );
        assert_eq!(fm.title.as_deref(), Some("Hello world"));
        assert_eq!(fm.slug.as_deref(), Some("it's: #1"));
        assert_eq!(fm.summary.as_deref(), Some("A: B # not a comment \"q\" é"));
        assert_eq!(fm.date.as_deref(), Some("2024-03-01 10:00"));
        assert_eq!(fm.used, ["title", "slug", "summary", "date"]);
        assert!(fm.ignored.is_empty() && fm.warnings.is_empty(), "{fm:?}");
    }

    #[test]
    fn yaml_flow_and_block_lists() {
        let fm = yaml("tags: [rust, \"a, b\", 'c']\ncategories:\n  - web\n  - Rust\nstray line");
        assert_eq!(fm.tags, ["rust", "a, b", "c", "web"]);
        assert_eq!(fm.used, ["tags", "categories"]);
        assert_eq!(fm.warnings, [Warning::Malformed]);
        let fm = yaml("tags:\n- one\n- two\ntitle: T");
        assert_eq!(fm.tags, ["one", "two"]);
        assert_eq!(fm.title.as_deref(), Some("T"));
        let fm = yaml("tags: one, two ,three");
        assert_eq!(fm.tags, ["one", "two", "three"]);
    }

    fn entries(body: &str) -> Vec<(String, Entry)> {
        let mut malformed = false;
        let out = parse_yaml(body, &mut malformed);
        assert!(!malformed, "{body}");
        out
    }

    #[test]
    fn yaml_block_scalars() {
        let got = entries(
            "a: |\n  line one\n  line two\n\n  after blank\n\
             b: >-\n  folded\n  text\n\n  para\n\
             c: |\n    keep\n      indented\n\
             d: |+2\n   x\n\
             e: |\n\
             f: plain\n  continued",
        );
        let s = |v: &str| Entry::Str(v.to_string());
        assert_eq!(
            got,
            [
                ("a".to_string(), s("line one\nline two\n\nafter blank")),
                ("b".to_string(), s("folded text\npara")),
                ("c".to_string(), s("keep\n  indented")),
                ("d".to_string(), s(" x")),
                ("e".to_string(), s("")),
                ("f".to_string(), s("plain continued")),
            ]
        );
        let fm = yaml("summary: |\n  line one\n  line two\ntitle: >\n  a\n\n  b");
        assert_eq!(fm.summary.as_deref(), Some("line one line two"));
        assert_eq!(fm.title.as_deref(), Some("a b"));
    }

    #[test]
    fn yaml_nulls_and_empty_lists() {
        let got = entries("a:\nb: ~\nc: null\nd: []\ne:\n  - x\n  -\n  - 'y'");
        assert_eq!(
            got,
            [
                ("a".to_string(), Entry::Null),
                ("b".to_string(), Entry::Null),
                ("c".to_string(), Entry::Null),
                ("d".to_string(), Entry::List(vec![])),
                (
                    "e".to_string(),
                    Entry::List(vec!["x".to_string(), "y".to_string()])
                ),
            ]
        );
    }

    #[test]
    fn yaml_anchors_aliases_tags_and_maps_are_skipped() {
        let fm = yaml(
            "base: &b\n  x: 1\n\
             title: *b\n\
             slug: !!str abc\n\
             author:\n  name: Kei\n  email: k@x\n\
             extra: {a: 1}\n\
             tags: [a, [b]]\n\
             summary: ok",
        );
        assert_eq!(fm.title, None);
        assert_eq!(fm.slug, None);
        assert!(fm.tags.is_empty());
        assert_eq!(fm.summary.as_deref(), Some("ok"));
        assert_eq!(
            fm.ignored,
            ["base", "title", "slug", "author", "extra", "tags"]
        );
    }

    #[test]
    fn yaml_alias_bomb_is_not_expanded() {
        let mut body = String::from("a: &a [x, x, x, x, x, x, x, x, x]\n");
        for i in 1..9 {
            body.push_str(&format!("b{i}: &b{i} [*a, *a, *a, *a, *a, *a, *a, *a]\n"));
        }
        body.push_str("title: T");
        let fm = yaml(&body);
        assert_eq!(fm.title.as_deref(), Some("T"));
        assert_eq!(fm.ignored.len(), 9);
    }

    #[test]
    fn unknown_keys_and_precedence() {
        let fm = yaml("draft: true\nlayout: post\nexcerpt: e\ndescription: d\nTitle: Big");
        assert_eq!(fm.summary.as_deref(), Some("d"));
        assert_eq!(fm.title.as_deref(), Some("Big"));
        assert_eq!(fm.ignored, ["draft", "layout", "excerpt"]);
        assert_eq!(fm.used, ["description", "Title"]);
        let fm = yaml("title: first\ntitle: second\ntitle:");
        assert_eq!(fm.title.as_deref(), Some("first"));
    }

    #[test]
    fn summary_and_tags_are_cut() {
        let long = "word ".repeat(100);
        let fm = yaml(&format!("summary: {long}"));
        let summary = fm.summary.unwrap();
        assert!(summary.chars().count() <= 300 && summary.ends_with("word"));
        assert!(fm.warnings.contains(&Warning::SummaryCut));
        let tags: Vec<String> = (0..25).map(|i| format!("t{i}")).collect();
        let fm = yaml(&format!("tags: [{}]\ncategories: [T1, x]", tags.join(", ")));
        assert_eq!(fm.tags.len(), 20);
        assert_eq!(fm.tags[19], "t19");
        assert!(fm.warnings.contains(&Warning::TagsCut));
        let fm = yaml("tags: [Rust, rust, ' ']\ncategories: RUST");
        assert_eq!(fm.tags, ["Rust"]);
    }

    #[test]
    fn toml_front_matter() {
        let text = "+++\ntitle = \"T: x\"\ntags = [\"a\", \"b\"]\ndate = 2024-01-02\ndraft = true\n[extra]\nx = 1\n+++\n# Body\n";
        let (fm, rest) = split(text);
        assert_eq!(rest, "# Body\n");
        assert_eq!(fm.format, Some(Format::Toml));
        assert_eq!(fm.title.as_deref(), Some("T: x"));
        assert_eq!(fm.tags, ["a", "b"]);
        assert_eq!(fm.date.as_deref(), Some("2024-01-02"));
        assert!(fm.ignored.contains(&"draft".to_string()));
        assert!(fm.ignored.contains(&"extra".to_string()));
        let (fm, rest) = split("+++\ntitle = \n+++\nx");
        assert_eq!(rest, "x");
        assert_eq!(fm.warnings, [Warning::Malformed]);
        assert_eq!(fm.title, None);
        let deep = format!("+++\na = {}{}\n+++\nx", "[".repeat(5000), "]".repeat(5000));
        let (fm, rest) = split(&deep);
        assert_eq!(rest, "x");
        assert_eq!(fm.warnings, [Warning::Malformed]);
    }

    #[test]
    fn delimiters_bom_and_crlf() {
        let (fm, rest) = split("\u{feff}---\r\ntitle: A\r\n---\r\nBody");
        assert_eq!(fm.title.as_deref(), Some("A"));
        assert_eq!(rest, "Body");
        let (fm, rest) = split("---\ntitle: A\n...\nBody");
        assert_eq!(fm.title.as_deref(), Some("A"));
        assert_eq!(rest, "Body");
        // Not at the start, or a thematic break followed by a blank line.
        for text in [
            "\n---\ntitle: A\n---\n",
            "---\n\ntext\n\n---\nmore",
            "--- x\ntitle: A\n---\n",
        ] {
            let (fm, rest) = split(text);
            assert_eq!(fm, FrontMatter::default(), "{text:?}");
            assert_eq!(rest, text);
        }
    }

    #[test]
    fn unterminated_block_is_kept_as_markdown() {
        let text = "---\ntitle: A\nno end";
        let (fm, rest) = split(text);
        assert_eq!(rest, text);
        assert_eq!(fm.title, None);
        assert_eq!(fm.warnings, [Warning::Unterminated]);
    }

    #[test]
    fn oversized_block_is_removed_unread() {
        let text = format!(
            "---\ntitle: A\nx: {}\n---\nBody",
            "y".repeat(FRONT_MATTER_MAX)
        );
        let (fm, rest) = split(&text);
        assert_eq!(rest, "Body");
        assert_eq!(fm.title, None);
        assert_eq!(fm.format, Some(Format::Yaml));
        assert_eq!(fm.warnings, [Warning::TooLarge]);
    }

    #[test]
    fn malformed_yaml_lines_are_reported_once() {
        let fm = yaml("title: A\n  more words\njust text\nslug: \"open\nauthor: a\n  b: c");
        assert_eq!(fm.title.as_deref(), Some("A more words"));
        assert_eq!(fm.warnings, [Warning::Malformed]);
        assert_eq!(fm.ignored, ["slug", "author"]);
    }
}
