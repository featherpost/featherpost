//! The title and visible text of a page, for the post's title, search
//! and excerpt.

use crate::services::posts::MAX_TITLE_CHARS;

/// Most characters of entry text kept for search.
const MAX_TEXT_CHARS: usize = 100_000;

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

/// `text` without a leading `title`: a page's text usually opens with an
/// `<h1>` repeating its `<title>`, which lists already show above the
/// excerpt. Unchanged when it does not start with the whole title.
pub fn after_title<'a>(text: &'a str, title: Option<&str>) -> &'a str {
    let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) else {
        return text;
    };
    let text = text.trim_start();
    match text.strip_prefix(title) {
        Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => rest.trim_start(),
        _ => text,
    }
}

/// The number of words in `text` (runs of non-space characters).
pub(super) fn word_count(text: &str) -> i64 {
    i64::try_from(text.split_whitespace().count()).unwrap_or(i64::MAX)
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

#[cfg(test)]
mod tests {
    use super::super::EXCERPT_CHARS;
    use super::*;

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
    fn the_excerpt_skips_a_heading_that_repeats_the_title() {
        let text = "Trang demo tương tác Một trang HTML nhỏ.";
        assert_eq!(
            after_title(text, Some("Trang demo tương tác")),
            "Một trang HTML nhỏ."
        );
        // Only the whole title at the very start, on a word boundary.
        assert_eq!(
            after_title(text, Some("Trang demo")),
            "tương tác Một trang HTML nhỏ."
        );
        assert_eq!(after_title(text, Some("Trang dem")), text);
        assert_eq!(after_title(text, Some("Khác")), text);
        assert_eq!(after_title(text, None), text);
        assert_eq!(after_title("Tiêu đề", Some("Tiêu đề")), "");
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
}
