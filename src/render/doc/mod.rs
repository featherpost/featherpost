//! Rich-text documents: TipTap (ProseMirror) JSON rendered to HTML from an
//! allow-list of nodes, marks and attributes (docs/security.md §4.5).
//!
//! The allow-list (anything else: unknown nodes keep only their children,
//! unknown marks and attributes that fail their check are dropped):
//!
//! | JSON | HTML | Attribute rules |
//! |---|---|---|
//! | `paragraph`, `heading` | `<p>`, `<h2>`–`<h4>` | `level` clamped to 2..=4; `textAlign` center/right/justify → `align-*` class; h2 and h3 get `id="h-…"` |
//! | `text`, `hardBreak`, `horizontalRule` | escaped text, `<br>`, `<hr>` | |
//! | `blockquote`, `bulletList`, `orderedList`, `listItem` | `<blockquote>`, `<ul>`, `<ol>`, `<li>` | `start` 2..=1000000 |
//! | `codeBlock` | `<pre><code>` | `language` `[a-z0-9+#-]{1,20}` → `language-*` class |
//! | `table`, `tableRow`, `tableHeader`, `tableCell` | `<table><tbody>`, `<tr>`, `<th>`, `<td>` | `colspan`/`rowspan` 2..=20 |
//! | `image` | `<img loading="lazy">` | `src` must be `http(s)://` or exactly a stored image URL `/media/<aa>/<sha256>.<ext>` ([`media_url`](crate::render::media_url)); `alt`, `title` escaped |
//! | `callout` | `<aside class="callout callout-*">` | `kind` note/tip/warning |
//! | `embed` | `<div class="embed"><iframe>` | YouTube ID (11 chars) → youtube-nocookie.com; Vimeo numeric ID |
//! | marks `bold`, `italic`, `underline`, `strike`, `code` | `<strong>`, `<em>`, `<u>`, `<s>`, `<code>` | |
//! | mark `link` | `<a href>` | http/https/mailto, `/path` (not `//`), `#fragment`; `rel="noopener noreferrer"` on http(s) |
//! | mark `textStyle` | `<span>` | `color` `#rrggbb`; `fontFamily` from [`FONTS`] → class |
//! | mark `highlight` | `<mark>` | `color` `#rrggbb` → background colour |

use serde_json::{Map, Value};

use crate::render::media_url::parse_media_url;
use crate::render::slug::slugify;

/// Longest part of a heading id after `h-`.
const MAX_ID_SLUG: usize = 80;

/// A rendered document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub html: String,
    /// Plain text for search and summaries: one line per block.
    pub text: String,
    /// Font names used, without duplicates, in order of first use.
    pub fonts: Vec<String>,
    /// h2 and h3 headings in document order.
    pub outline: Vec<Heading>,
    /// Whitespace-separated words in `text`.
    pub word_count: u32,
}

/// An h2 or h3 heading with the `id` it carries in the HTML.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Heading {
    pub level: u8,
    pub id: String,
    pub text: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DocError {
    #[error("document too large")]
    TooLarge,
    #[error("document nested too deeply")]
    TooDeep,
    #[error("not a valid document")]
    Invalid,
}

pub const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;
/// Deepest bracket nesting accepted in the JSON (objects and arrays).
/// Kept under serde_json's own limit of 128 so depth errors are ours.
pub const MAX_DEPTH: usize = 100;

/// Fonts an author may pick: (name in the JSON, CSS class), from the
/// font catalog.
pub static FONTS: std::sync::LazyLock<Vec<(&'static str, &'static str)>> =
    std::sync::LazyLock::new(|| {
        super::fonts::CATALOG
            .iter()
            .map(|f| (f.name, f.class))
            .collect()
    });

/// Node names `node()` handles. `web/schema.json` must be a subset.
pub const NODES: &[&str] = &[
    "text",
    "paragraph",
    "heading",
    "hardBreak",
    "horizontalRule",
    "blockquote",
    "bulletList",
    "orderedList",
    "listItem",
    "codeBlock",
    "table",
    "tableRow",
    "tableHeader",
    "tableCell",
    "image",
    "callout",
    "embed",
];

/// Mark names `mark()` handles. `web/schema.json` must be a subset.
pub const MARKS: &[&str] = &[
    "bold",
    "italic",
    "underline",
    "strike",
    "code",
    "link",
    "textStyle",
    "highlight",
];

/// The document a new post starts with.
pub fn empty_doc() -> &'static str {
    r#"{"type":"doc","content":[]}"#
}

/// Render TipTap JSON to HTML. Unknown nodes render their children only;
/// unknown marks and attributes that fail their check are dropped.
pub fn render(json: &str) -> Result<Rendered, DocError> {
    if json.len() > MAX_JSON_BYTES {
        return Err(DocError::TooLarge);
    }
    if nesting(json) > MAX_DEPTH {
        return Err(DocError::TooDeep);
    }
    let root: Value = serde_json::from_str(json).map_err(|_| DocError::Invalid)?;
    if root.get("type").and_then(Value::as_str) != Some("doc") {
        return Err(DocError::Invalid);
    }
    let mut out = Writer::default();
    out.children(&root);
    let text = out.text.trim().to_string();
    let word_count = u32::try_from(text.split_whitespace().count()).unwrap_or(u32::MAX);
    Ok(Rendered {
        html: crate::render::sanitize::clean(&out.html),
        text,
        fonts: out.fonts,
        outline: out.outline,
        word_count,
    })
}

/// Deepest nesting of `{`/`[` outside strings, without parsing.
fn nesting(json: &str) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for b in json.bytes() {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                max = max.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

#[derive(Default)]
struct Writer {
    html: String,
    text: String,
    fonts: Vec<String>,
    outline: Vec<Heading>,
    /// Inside another heading: such a heading gets no id because it never
    /// enters the outline.
    nested: bool,
}

fn attrs(node: &Value) -> Option<&Map<String, Value>> {
    node.get("attrs").and_then(Value::as_object)
}

fn attr_str<'a>(node: &'a Value, name: &str) -> Option<&'a str> {
    attrs(node)?.get(name)?.as_str()
}

fn attr_int(node: &Value, name: &str) -> Option<i64> {
    attrs(node)?.get(name)?.as_i64()
}

impl Writer {
    fn children(&mut self, node: &Value) {
        if let Some(children) = node.get("content").and_then(Value::as_array) {
            for child in children {
                self.node(child);
            }
        }
    }

    fn block(&mut self, open: &str, node: &Value, close: &str) {
        self.html.push_str(open);
        self.children(node);
        self.html.push_str(close);
        self.text.push('\n');
    }

    fn node(&mut self, node: &Value) {
        let kind = node.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "text" => self.text_node(node),
            "paragraph" => {
                let open = format!("<p{}>", align_class(node));
                self.block(&open, node, "</p>");
            }
            "heading" => self.heading(node),
            "hardBreak" => {
                self.html.push_str("<br>");
                self.text.push('\n');
            }
            "horizontalRule" => {
                self.html.push_str("<hr>");
                self.text.push('\n');
            }
            "blockquote" => self.block("<blockquote>", node, "</blockquote>"),
            "bulletList" => self.block("<ul>", node, "</ul>"),
            "orderedList" => {
                let open = match attr_int(node, "start") {
                    Some(n @ 2..=1_000_000) => format!(r#"<ol start="{n}">"#),
                    _ => "<ol>".to_string(),
                };
                self.block(&open, node, "</ol>");
            }
            "listItem" => self.block("<li>", node, "</li>"),
            "codeBlock" => {
                let open = match attr_str(node, "language").filter(|l| valid_language(l)) {
                    Some(lang) => format!(r#"<pre><code class="language-{lang}">"#),
                    None => "<pre><code>".to_string(),
                };
                self.block(&open, node, "</code></pre>");
            }
            "table" => self.block("<table><tbody>", node, "</tbody></table>"),
            "tableRow" => self.block("<tr>", node, "</tr>"),
            "tableHeader" | "tableCell" => {
                let tag = if kind == "tableHeader" { "th" } else { "td" };
                let mut open = format!("<{tag}");
                for name in ["colspan", "rowspan"] {
                    if let Some(n @ 2..=20) = attr_int(node, name) {
                        open.push_str(&format!(r#" {name}="{n}""#));
                    }
                }
                open.push('>');
                self.block(&open, node, &format!("</{tag}>"));
            }
            "image" => self.image(node),
            "callout" => {
                let kind = attr_str(node, "kind")
                    .filter(|k| matches!(*k, "note" | "tip" | "warning"))
                    .unwrap_or("note");
                let open = format!(r#"<aside class="callout callout-{kind}">"#);
                self.block(&open, node, "</aside>");
            }
            "embed" => self.embed(node),
            _ => self.children(node),
        }
    }

    fn heading(&mut self, node: &Value) {
        let level = attr_int(node, "level").unwrap_or(2).clamp(2, 4) as u8;
        let mut inner = Writer {
            nested: true,
            ..Writer::default()
        };
        inner.children(node);
        self.text.push_str(&inner.text);
        for font in inner.fonts {
            if !self.fonts.contains(&font) {
                self.fonts.push(font);
            }
        }
        let id = if level <= 3 && !self.nested {
            let text = inner.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let id = self.heading_id(&text);
            self.outline.push(Heading {
                level,
                id: id.clone(),
                text,
            });
            format!(r#" id="{id}""#)
        } else {
            String::new()
        };
        self.html
            .push_str(&format!("<h{level}{id}{}>", align_class(node)));
        self.html.push_str(&inner.html);
        self.html.push_str(&format!("</h{level}>"));
        self.text.push('\n');
    }

    /// A unique `h-…` id for a heading: the slug of its text, `section-N`
    /// when the text has none, and `-2`, `-3`… on repeats. The part after
    /// `h-` never exceeds `MAX_ID_SLUG` characters, as the sanitizer
    /// requires: the base is cut to leave room for whatever suffix it needs.
    fn heading_id(&self, text: &str) -> String {
        let mut base = slugify(text);
        if base.is_empty() {
            base = format!("section-{}", self.outline.len() + 1);
        }
        let mut n = 1;
        loop {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!("-{n}")
            };
            let keep = MAX_ID_SLUG - suffix.len();
            let cut = &base[..base.len().min(keep)];
            let id = format!("h-{}{suffix}", cut.trim_end_matches('-'));
            if !self.outline.iter().any(|h| h.id == id) {
                return id;
            }
            n += 1;
        }
    }

    fn text_node(&mut self, node: &Value) {
        let Some(text) = node.get("text").and_then(Value::as_str) else {
            return;
        };
        // Control characters are invisible and dropped by the HTML parser;
        // drop them here too so the stored text matches what readers see.
        let text: String = text
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\t' | '\n'))
            .collect();
        let text = text.as_str();
        let marks: Vec<&Value> = node
            .get("marks")
            .and_then(Value::as_array)
            .map(|m| m.iter().collect())
            .unwrap_or_default();
        let mut closes = Vec::new();
        for mark in marks {
            if let Some((open, close)) = self.mark(mark) {
                self.html.push_str(&open);
                closes.push(close);
            }
        }
        self.html.push_str(&escape(text));
        for close in closes.iter().rev() {
            self.html.push_str(close);
        }
        self.text.push_str(text);
    }

    /// Opening and closing tags for a mark, or `None` to drop it.
    fn mark(&mut self, mark: &Value) -> Option<(String, &'static str)> {
        let kind = mark.get("type").and_then(Value::as_str)?;
        Some(match kind {
            "bold" => ("<strong>".into(), "</strong>"),
            "italic" => ("<em>".into(), "</em>"),
            "underline" => ("<u>".into(), "</u>"),
            "strike" => ("<s>".into(), "</s>"),
            "code" => ("<code>".into(), "</code>"),
            "link" => {
                let href = attr_str(mark, "href")?.trim();
                let kind = link_kind(href)?;
                let rel = if kind == LinkKind::External {
                    r#" rel="noopener noreferrer""#
                } else {
                    ""
                };
                (format!(r#"<a href="{}"{rel}>"#, escape(href)), "</a>")
            }
            "textStyle" => {
                let color = attr_str(mark, "color").filter(|c| valid_color(c));
                let font = attr_str(mark, "fontFamily")
                    .and_then(|f| FONTS.iter().find(|(name, _)| *name == f));
                if color.is_none() && font.is_none() {
                    return None;
                }
                let mut open = String::from("<span");
                if let Some((name, class)) = font {
                    open.push_str(&format!(r#" class="{class}""#));
                    if !self.fonts.iter().any(|f| f == name) {
                        self.fonts.push(name.to_string());
                    }
                }
                if let Some(color) = color {
                    open.push_str(&format!(r#" style="color:{color}""#));
                }
                open.push('>');
                (open, "</span>")
            }
            "highlight" => match attr_str(mark, "color").filter(|c| valid_color(c)) {
                Some(color) => (
                    format!(r#"<mark style="background-color:{color}">"#),
                    "</mark>",
                ),
                None => ("<mark>".into(), "</mark>"),
            },
            _ => return None,
        })
    }

    fn image(&mut self, node: &Value) {
        let Some(src) = attr_str(node, "src").map(str::trim) else {
            return;
        };
        if link_kind(src) != Some(LinkKind::External) && parse_media_url(src).is_none() {
            return;
        }
        self.html
            .push_str(&format!(r#"<img src="{}""#, escape(src)));
        if let Some(alt) = attr_str(node, "alt") {
            self.html.push_str(&format!(r#" alt="{}""#, escape(alt)));
        }
        if let Some(title) = attr_str(node, "title") {
            self.html
                .push_str(&format!(r#" title="{}""#, escape(title)));
        }
        self.html.push_str(r#" loading="lazy">"#);
        self.text.push('\n');
    }

    fn embed(&mut self, node: &Value) {
        let id = attr_str(node, "id").unwrap_or("");
        let src = match attr_str(node, "provider") {
            Some("youtube")
                if id.len() == 11
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
            {
                format!("https://www.youtube-nocookie.com/embed/{id}")
            }
            Some("vimeo")
                if (1..=12).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) =>
            {
                format!("https://player.vimeo.com/video/{id}")
            }
            _ => return,
        };
        self.html.push_str(&format!(
            r#"<div class="embed"><iframe src="{src}" title="Video" allowfullscreen="" loading="lazy" referrerpolicy="strict-origin-when-cross-origin"></iframe></div>"#
        ));
        self.text.push('\n');
    }
}

fn align_class(node: &Value) -> &'static str {
    match attr_str(node, "textAlign") {
        Some("center") => r#" class="align-center""#,
        Some("right") => r#" class="align-right""#,
        Some("justify") => r#" class="align-justify""#,
        _ => "",
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LinkKind {
    /// `http`/`https`.
    External,
    /// `mailto`, `/path` or `#fragment`.
    Other,
}

/// Classify an (already trimmed) URL, or `None` if it is not allowed.
/// Shared with the Markdown importer, which keeps exactly the links this
/// renderer keeps.
pub(crate) fn link_kind(url: &str) -> Option<LinkKind> {
    // Browsers delete tabs and newlines inside URLs, so "/\t/x" would become
    // the external "//x". No control character is ever needed in a link.
    if url.chars().any(char::is_control) {
        return None;
    }
    if url.starts_with('#')
        || (url.starts_with('/') && !url.starts_with("//") && !url.starts_with("/\\"))
    {
        return Some(LinkKind::Other);
    }
    let (scheme, _) = url.split_once(':')?;
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https"
            if url[scheme.len()..].starts_with("://") && url.len() > scheme.len() + 3 =>
        {
            Some(LinkKind::External)
        }
        "mailto" => Some(LinkKind::Other),
        _ => None,
    }
}

fn valid_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_language(l: &str) -> bool {
    (1..=20).contains(&l.len())
        && l.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'#' | b'-')
        })
}

/// Escape text for HTML content and double-quoted attributes.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(content: &str) -> String {
        format!(r#"{{"type":"doc","content":[{content}]}}"#)
    }
    fn para(inner: &str) -> String {
        format!(r#"{{"type":"paragraph","content":[{inner}]}}"#)
    }
    fn text(t: &str) -> String {
        format!(
            r#"{{"type":"text","text":{}}}"#,
            serde_json::to_string(t).unwrap()
        )
    }
    fn marked(t: &str, marks: &str) -> String {
        format!(
            r#"{{"type":"text","text":{},"marks":[{marks}]}}"#,
            serde_json::to_string(t).unwrap()
        )
    }
    fn link(href: &str) -> String {
        let href = serde_json::to_string(href).unwrap();
        render(&doc(&para(&marked(
            "x",
            &format!(r#"{{"type":"link","attrs":{{"href":{href}}}}}"#),
        ))))
        .unwrap()
        .html
    }
    fn node(json: &str) -> String {
        render(&doc(json)).unwrap().html
    }

    fn heading(level: u8, t: &str) -> String {
        format!(
            r#"{{"type":"heading","attrs":{{"level":{level}}},"content":[{}]}}"#,
            text(t)
        )
    }

    fn headings(items: &[(u8, &str)]) -> Rendered {
        let nodes: Vec<String> = items.iter().map(|(l, t)| heading(*l, t)).collect();
        render(&doc(&nodes.join(","))).unwrap()
    }

    #[test]
    fn headings_get_ids_and_outline() {
        let r = headings(&[
            (2, "Giới thiệu"),
            (3, "WAL"),
            (2, "Giới thiệu"),
            (4, "Deep"),
        ]);
        assert!(r.html.contains(r#"<h2 id="h-gioi-thieu">"#), "{}", r.html);
        assert!(r.html.contains(r#"<h3 id="h-wal">"#));
        assert!(r.html.contains(r#"<h2 id="h-gioi-thieu-2">"#));
        assert!(r.html.contains("<h4>Deep</h4>"));
        assert_eq!(
            r.outline.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
            ["h-gioi-thieu", "h-wal", "h-gioi-thieu-2"]
        );
        assert_eq!((r.outline[1].level, r.outline[1].text.as_str()), (3, "WAL"));
    }

    #[test]
    fn heading_without_slug_text_gets_numbered_id() {
        let r = headings(&[(2, "!!!"), (2, "???")]);
        assert_eq!(
            r.outline.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
            ["h-section-1", "h-section-2"]
        );
        assert!(r.html.contains(r#"<h2 id="h-section-1">"#));
    }

    #[test]
    fn long_heading_ids_stay_valid() {
        let long = "a".repeat(200);
        let r = headings(&[(2, &long), (2, &long)]);
        for h in &r.outline {
            assert!(h.id.len() <= 82, "{}", h.id);
        }
        assert_ne!(r.outline[0].id, r.outline[1].id);
        assert!(r.html.contains(&format!(r#"id="{}""#, r.outline[1].id)));
    }

    #[test]
    fn editor_font_list_matches_the_catalog() {
        // The editor page builds `data-fonts` from the catalog, and the
        // editor stylesheet carries a rule for every family in it.
        let renderer: Vec<&str> = FONTS.iter().map(|(name, _)| *name).collect();
        let catalog: Vec<&str> = crate::render::fonts::CATALOG
            .iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(renderer, catalog);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let css = std::fs::read_to_string(root.join("web/src/editor.css")).unwrap();
        for name in catalog {
            assert!(
                css.contains(&format!("[style*=\"font-family: {name}\"]")),
                "{name}"
            );
        }
        let template = std::fs::read_to_string(root.join("templates/admin/editor.html")).unwrap();
        assert!(template.contains("data-fonts=\"{{ fonts_data }}\""));
    }

    #[test]
    fn nested_heading_ids_match_the_outline() {
        let nested = format!(
            r#"{{"type":"heading","attrs":{{"level":2}},"content":[{},{}]}}"#,
            text("outer "),
            heading(3, "inner")
        );
        let r = render(&doc(&format!("{nested},{}", heading(2, "inner")))).unwrap();
        let ids: Vec<&str> = r.outline.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids.len(), 2, "{ids:?} {}", r.html);
        for part in r.html.split(r#" id=""#).skip(1) {
            let id = part.split('"').next().unwrap();
            assert!(ids.contains(&id), "{id} not in outline {ids:?}: {}", r.html);
        }
        assert_eq!(r.html.matches(" id=\"").count(), ids.len(), "{}", r.html);
    }

    #[test]
    fn heading_ids_stay_bounded_with_many_duplicates() {
        let long = "a".repeat(200);
        let items: Vec<(u8, &str)> = (0..1_100).map(|_| (2, long.as_str())).collect();
        let r = headings(&items);
        let mut seen = std::collections::HashSet::new();
        for h in &r.outline {
            assert!(h.id.len() <= 82, "{} ({})", h.id, h.id.len());
            assert!(seen.insert(h.id.clone()), "duplicate {}", h.id);
        }
        assert_eq!(seen.len(), 1_100);
    }

    #[test]
    fn word_count_counts_whitespace_tokens() {
        let r = render(&doc(&para(&text("Một hai  ba\nbốn")))).unwrap();
        assert_eq!(r.word_count, 4);
        assert_eq!(render(&doc("")).unwrap().word_count, 0);
    }

    #[test]
    fn paragraph_and_marks() {
        let r = render(&doc(&para(&marked(
            "a<b",
            r#"{"type":"bold"},{"type":"italic"}"#,
        ))))
        .unwrap();
        assert_eq!(r.html, "<p><strong><em>a&lt;b</em></strong></p>");
        assert_eq!(r.text, "a<b");
    }

    #[test]
    fn heading_levels_are_clamped() {
        assert_eq!(
            node(&format!(
                r#"{{"type":"heading","attrs":{{"level":1}},"content":[{}]}}"#,
                text("t")
            )),
            r#"<h2 id="h-t">t</h2>"#
        );
        assert_eq!(
            node(&format!(
                r#"{{"type":"heading","attrs":{{"level":6}},"content":[{}]}}"#,
                text("t")
            )),
            "<h4>t</h4>"
        );
    }

    #[test]
    fn link_schemes() {
        for bad in [
            "javascript:alert(1)",
            " JaVaScRiPt:x",
            "data:text/html,x",
            "//evil.example",
            "vbscript:x",
            "java\tscript:x",
        ] {
            let html = link(bad);
            assert!(!html.contains("<a"), "{bad}: {html}");
            assert!(html.contains('x'));
        }
        assert_eq!(
            link("https://x.y/"),
            r#"<p><a href="https://x.y/" rel="noopener noreferrer">x</a></p>"#
        );
        assert_eq!(link("/posts/a"), r#"<p><a href="/posts/a">x</a></p>"#);
        assert!(link("mailto:a@b.c").contains(r#"href="mailto:a@b.c""#));
        assert!(link("#top").contains(r##"href="#top""##));
    }

    #[test]
    fn image_requires_http() {
        for bad in ["javascript:x", "data:image/png;base64,AA", ""] {
            let html = node(&format!(
                r#"{{"type":"image","attrs":{{"src":"{bad}","alt":"a"}}}}"#
            ));
            assert!(!html.contains("<img"), "{bad}: {html}");
        }
        let html = node(r#"{"type":"image","attrs":{"src":"https://x.y/a.png","alt":"a\"b"}}"#);
        assert_eq!(
            html,
            r#"<img src="https://x.y/a.png" alt="a&quot;b" loading="lazy">"#
        );
    }

    #[test]
    fn image_accepts_stored_media_urls() {
        let img = |src: &str| {
            node(&format!(
                r#"{{"type":"image","attrs":{{"src":"{src}","alt":"a"}}}}"#
            ))
        };
        let sha = format!("ab{}", "0123456789abcdef".repeat(4).get(2..).unwrap());
        assert_eq!(sha.len(), 64);
        for ext in ["png", "jpg", "gif", "webp"] {
            let src = format!("/media/ab/{sha}.{ext}");
            assert_eq!(
                img(&src),
                format!(r#"<img src="{src}" alt="a" loading="lazy">"#)
            );
        }
        for bad in [
            "/media/../x.png".to_string(),
            format!("/media/zz/{sha}.png"),
            format!("/media/cd/{sha}.png"),
            format!("/media/ab/{}.png", sha.to_uppercase()),
            format!("/media/ab/{sha}.svg"),
            // A variant is served, but content names originals only.
            format!("/media/ab/{sha}-640.webp"),
            format!("/media/ab/{sha}.png?x=1"),
            format!("/media/ab/{sha}.png#x"),
            format!(" /media/ab/{sha}.png/"),
            format!("/media/ab/ab/{sha}.png"),
            format!("//media/ab/{sha}.png"),
            format!("media/ab/{sha}.png"),
            "/other.png".to_string(),
            "/posts/a".to_string(),
            "x.png".to_string(),
        ] {
            assert!(!img(&bad).contains("<img"), "{bad}");
        }
    }

    /// The id rules shared with `web/src/nodes/embed.js` (its tests read
    /// the same file).
    #[test]
    fn embeds_follow_the_shared_fixture() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/editor/embeds.json"))
                .unwrap();
        for case in fixture["ids"].as_array().unwrap() {
            let attrs = serde_json::json!({"provider": case["provider"], "id": case["id"]});
            let html = node(&serde_json::json!({"type": "embed", "attrs": attrs}).to_string());
            match case["src"].as_str() {
                Some(src) => assert!(html.contains(&format!(r#"src="{src}""#)), "{case}: {html}"),
                None => assert!(!html.contains("<iframe"), "{case}: {html}"),
            }
        }
    }

    #[test]
    fn embeds() {
        let yt = node(r#"{"type":"embed","attrs":{"provider":"youtube","id":"dQw4w9WgXcQ"}}"#);
        assert!(
            yt.contains(r#"src="https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ""#),
            "{yt}"
        );
        let vimeo = node(r#"{"type":"embed","attrs":{"provider":"vimeo","id":"76979871"}}"#);
        assert!(
            vimeo.contains(r#"src="https://player.vimeo.com/video/76979871""#),
            "{vimeo}"
        );
        assert!(
            !node(r#"{"type":"embed","attrs":{"provider":"youtube","id":"x\" onload=\"y"}}"#)
                .contains("<iframe")
        );
        assert!(
            !node(r#"{"type":"embed","attrs":{"provider":"evil","id":"dQw4w9WgXcQ"}}"#)
                .contains("<iframe")
        );
    }

    #[test]
    fn colors_and_fonts() {
        let style = |attrs: &str| {
            render(&doc(&para(&marked(
                "x",
                &format!(r#"{{"type":"textStyle","attrs":{attrs}}}"#),
            ))))
            .unwrap()
        };
        assert_eq!(
            style(r##"{"color":"#ff0000"}"##).html,
            r#"<p><span style="color:#ff0000">x</span></p>"#
        );
        assert!(
            !style(r#"{"color":"red;background:url(x)"}"#)
                .html
                .contains("style=")
        );
        let lora = style(r#"{"fontFamily":"Lora"}"#);
        assert_eq!(lora.html, r#"<p><span class="font-lora">x</span></p>"#);
        assert_eq!(lora.fonts, ["Lora"]);
        let merri = style(r#"{"fontFamily":"Merriweather"}"#);
        assert_eq!(
            merri.html,
            r#"<p><span class="font-merriweather">x</span></p>"#
        );
        let comic = style(r#"{"fontFamily":"Comic Sans"}"#);
        assert!(!comic.html.contains("class="));
        assert!(comic.fonts.is_empty());
        let hl = render(&doc(&para(&marked(
            "x",
            r##"{"type":"highlight","attrs":{"color":"#fdf0c4"}}"##,
        ))))
        .unwrap();
        assert_eq!(
            hl.html,
            r#"<p><mark style="background-color:#fdf0c4">x</mark></p>"#
        );
    }

    #[test]
    fn inter_and_source_serif_are_post_fonts() {
        let font = |name: &str| {
            let m = marked(
                "x",
                &format!(r#"{{"type":"textStyle","attrs":{{"fontFamily":"{name}"}}}}"#),
            );
            render(&doc(&para(&m))).unwrap()
        };
        let inter = font("Inter");
        assert_eq!(inter.html, r#"<p><span class="font-inter">x</span></p>"#);
        assert_eq!(inter.fonts, ["Inter"]);
        let serif = font("Source Serif 4");
        assert_eq!(
            serif.html,
            r#"<p><span class="font-source-serif-4">x</span></p>"#
        );
        assert_eq!(serif.fonts, ["Source Serif 4"]);
    }

    #[test]
    fn fonts_are_listed_once_in_order() {
        let a = marked("a", r#"{"type":"textStyle","attrs":{"fontFamily":"Lora"}}"#);
        let b = marked(
            "b",
            r#"{"type":"textStyle","attrs":{"fontFamily":"Noto Serif"}}"#,
        );
        let r = render(&doc(&para(&format!("{a},{b},{a}")))).unwrap();
        assert_eq!(r.fonts, ["Lora", "Noto Serif"]);
    }

    #[test]
    fn unknown_nodes_keep_their_text() {
        let r = render(&doc(&format!(
            r#"{{"type":"script","content":[{}]}}"#,
            text("hi")
        )))
        .unwrap();
        assert_eq!(r.html, "hi");
        let r = render(&doc(&para(&marked("hi", r#"{"type":"evil"}"#)))).unwrap();
        assert_eq!(r.html, "<p>hi</p>");
    }

    #[test]
    fn link_with_control_characters_is_dropped() {
        for bad in [
            "/\t/evil.example",
            "/\n/evil.example",
            "/\r/evil.example",
            "https://a\u{0}b/",
        ] {
            let html = link(bad);
            assert!(!html.contains("<a"), "{bad:?}: {html}");
        }
        assert!(link("/posts/a b").contains("<a"));
    }

    #[test]
    fn control_characters_are_removed_from_text() {
        let r = render(&doc(&para(&text("a\u{0}b\u{7}c\td")))).unwrap();
        assert_eq!(r.text, "abc\td");
        assert_eq!(r.html, "<p>abc\td</p>");
    }

    #[test]
    fn rejects_deep_nesting() {
        let n = 10_000;
        let json = format!(
            "{}{}{}",
            r#"{"type":"doc","content":["#.to_string()
                + &r#"{"type":"blockquote","content":["#.repeat(n),
            text("x"),
            "]}".repeat(n) + "]}"
        );
        assert!(matches!(render(&json), Err(DocError::TooDeep)));
    }

    #[test]
    fn rejects_oversized_input() {
        assert!(matches!(
            render(&"a".repeat(MAX_JSON_BYTES + 1)),
            Err(DocError::TooLarge)
        ));
    }

    #[test]
    fn rejects_invalid_json() {
        for bad in ["{", "[]", r#"{"type":"paragraph"}"#, "null"] {
            assert!(matches!(render(bad), Err(DocError::Invalid)), "{bad}");
        }
        assert_eq!(render(empty_doc()).unwrap().html, "");
    }

    #[test]
    fn plain_text_blocks() {
        let r = render(&doc(&format!(
            "{},{}",
            para(&text("a")),
            para(&format!(
                r#"{},{{"type":"hardBreak"}},{}"#,
                text("b"),
                text("c")
            ))
        )))
        .unwrap();
        assert_eq!(r.text, "a\nb\nc");
        assert_eq!(r.html, "<p>a</p><p>b<br>c</p>");
    }

    #[test]
    fn tables_and_code() {
        let cell = format!(r#"{{"type":"tableCell","content":[{}]}}"#, text("x"));
        let table =
            format!(r#"{{"type":"table","content":[{{"type":"tableRow","content":[{cell}]}}]}}"#);
        assert_eq!(
            node(&table),
            "<table><tbody><tr><td>x</td></tr></tbody></table>"
        );
        let th = r#"{"type":"tableHeader","attrs":{"colspan":2,"rowspan":99},"content":[]}"#;
        let table =
            format!(r#"{{"type":"table","content":[{{"type":"tableRow","content":[{th}]}}]}}"#);
        assert_eq!(
            node(&table),
            r#"<table><tbody><tr><th colspan="2"></th></tr></tbody></table>"#
        );
        let code = format!(
            r#"{{"type":"codeBlock","attrs":{{"language":"rust"}},"content":[{}]}}"#,
            text("fn a() {}")
        );
        assert_eq!(
            node(&code),
            r#"<pre><code class="language-rust">fn a() {}</code></pre>"#
        );
        let bad = format!(
            r#"{{"type":"codeBlock","attrs":{{"language":"a\" b"}},"content":[{}]}}"#,
            text("x")
        );
        assert_eq!(node(&bad), "<pre><code>x</code></pre>");
    }

    #[test]
    fn lists_quotes_callouts_alignment() {
        let li = format!(r#"{{"type":"listItem","content":[{}]}}"#, para(&text("i")));
        assert_eq!(
            node(&format!(
                r#"{{"type":"orderedList","attrs":{{"start":3}},"content":[{li}]}}"#
            )),
            r#"<ol start="3"><li><p>i</p></li></ol>"#
        );
        assert_eq!(
            node(&format!(
                r#"{{"type":"orderedList","attrs":{{"start":1}},"content":[{li}]}}"#
            )),
            "<ol><li><p>i</p></li></ol>"
        );
        assert_eq!(
            node(&format!(r#"{{"type":"bulletList","content":[{li}]}}"#)),
            "<ul><li><p>i</p></li></ul>"
        );
        assert_eq!(
            node(&format!(
                r#"{{"type":"blockquote","content":[{}]}}"#,
                para(&text("q"))
            )),
            "<blockquote><p>q</p></blockquote>"
        );
        assert_eq!(
            node(&format!(
                r#"{{"type":"callout","attrs":{{"kind":"tip"}},"content":[{}]}}"#,
                para(&text("c"))
            )),
            r#"<aside class="callout callout-tip"><p>c</p></aside>"#
        );
        assert_eq!(
            node(r#"{"type":"callout","attrs":{"kind":"x"},"content":[]}"#),
            r#"<aside class="callout callout-note"></aside>"#
        );
        assert_eq!(
            node(&format!(
                r#"{{"type":"paragraph","attrs":{{"textAlign":"center"}},"content":[{}]}}"#,
                text("c")
            )),
            r#"<p class="align-center">c</p>"#
        );
        assert_eq!(
            node(&format!(
                r#"{{"type":"paragraph","attrs":{{"textAlign":"left"}},"content":[{}]}}"#,
                text("c")
            )),
            "<p>c</p>"
        );
        assert_eq!(node(r#"{"type":"horizontalRule"}"#), "<hr>");
    }

    const EDITOR_SCHEMA: &str = include_str!("../../../web/schema.json");
    const EDITOR_FIXTURE: &str = include_str!("../../../tests/fixtures/editor/all-nodes.json");

    #[test]
    fn editor_schema_is_supported() {
        let schema: Value = serde_json::from_str(EDITOR_SCHEMA).unwrap();
        for (key, supported) in [("nodes", NODES), ("marks", MARKS)] {
            let names = schema[key].as_array().unwrap();
            assert!(!names.is_empty());
            for name in names {
                let name = name.as_str().unwrap();
                assert!(supported.contains(&name), "{key}: {name} is not rendered");
            }
        }
    }

    #[test]
    fn editor_fixture_renders_every_node() {
        fn collect(v: &Value, nodes: &mut Vec<String>, marks: &mut Vec<String>) {
            if let Some(t) = v.get("type").and_then(Value::as_str) {
                nodes.push(t.to_string());
            }
            for m in v
                .get("marks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                marks.push(m["type"].as_str().unwrap().to_string());
            }
            for c in v
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                collect(c, nodes, marks);
            }
        }
        let fixture: Value = serde_json::from_str(EDITOR_FIXTURE).unwrap();
        let schema: Value = serde_json::from_str(EDITOR_SCHEMA).unwrap();
        let (mut used_nodes, mut used_marks) = (Vec::new(), Vec::new());
        collect(&fixture, &mut used_nodes, &mut used_marks);
        for (key, used) in [("nodes", &used_nodes), ("marks", &used_marks)] {
            for name in schema[key].as_array().unwrap() {
                let name = name.as_str().unwrap();
                assert!(
                    used.iter().any(|u| u == name),
                    "fixture does not use {key} {name}"
                );
            }
        }
        let html = render(EDITOR_FIXTURE).unwrap().html;
        for needle in [
            r#"<h2 id="h-heading-two""#,
            r#"<h3 id="h-heading-three">"#,
            "<ul>",
            "<ol",
            "<blockquote>",
            "<pre><code",
            "<table>",
            "<img",
            r#"class="callout"#,
            "youtube-nocookie.com/embed/",
            "<strong>",
            "<em>",
            "<u>",
            "<s>",
            "<code>",
            "<a href",
            r##"style="color:#"##,
            r#"class="font-"#,
            "<mark",
            r#"class="align-center""#,
            "<hr>",
            "<br>",
            "<li>",
            "<tr>",
            "<th",
            "<td",
        ] {
            assert!(html.contains(needle), "missing {needle} in {html}");
        }
    }
}
