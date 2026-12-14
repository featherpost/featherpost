//! The HTML writer: one method per node, the marks, and the attribute
//! checks of the allow-list.

use serde_json::{Map, Value};

use super::document::Heading;
use super::links::{LinkKind, link_kind};
use crate::render::media_url::parse_media_url;
use crate::render::slug::slugify;

/// Longest part of a heading id after `h-`.
const MAX_ID_SLUG: usize = 80;

/// Fonts an author may pick: (name in the JSON, CSS class), from the
/// font catalog.
pub static FONTS: std::sync::LazyLock<Vec<(&'static str, &'static str)>> =
    std::sync::LazyLock::new(|| {
        crate::render::fonts::CATALOG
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

#[derive(Default)]
pub(super) struct Writer {
    pub(super) html: String,
    pub(super) text: String,
    pub(super) fonts: Vec<String>,
    pub(super) outline: Vec<Heading>,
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
    pub(super) fn children(&mut self, node: &Value) {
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
