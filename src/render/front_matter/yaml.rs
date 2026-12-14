//! The YAML subset: top-level `key: value` lines only, read line by line
//! in one pass (each line is looked at a fixed number of times): plain,
//! single- and double-quoted scalars, flow lists `[a, b]`, block lists
//! (`- item`) and `|`/`>` block scalars. Nested maps, flow maps, anchors,
//! aliases and tags are skipped whole (never expanded) and their key named
//! in `ignored`.

use super::Entry;

pub(super) fn parse_yaml(src: &str, malformed: &mut bool) -> Vec<(String, Entry)> {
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
