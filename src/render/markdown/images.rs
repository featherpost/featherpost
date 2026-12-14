//! Images (Markdown, wikilink and a lone `<img>` tag) and inline HTML.

use pulldown_cmark::LinkType;
use serde_json::{Value, json};

use super::builder::{Builder, ImageFrame, Sink};
use super::convert::{ImageRef, Resolved};
use super::inline::Marks;
use crate::render::doc::{LinkKind, link_kind};
use crate::render::media_url::parse_media_url;

impl Builder<'_, '_> {
    pub(super) fn finish_image(&mut self, img: ImageFrame) {
        let (alt, wikilink) = match img.link_type {
            // `![[file|300]]` and `![[file|300x200]]` give a size, not alt.
            LinkType::WikiLink { has_pothole: true } if !is_size(&img.alt) => (img.alt, true),
            LinkType::WikiLink { .. } => (String::new(), true),
            _ => (img.alt, false),
        };
        let title = (!img.title.is_empty()).then_some(img.title.as_str());
        self.image_block(&img.dest, alt.trim(), title, wikilink);
    }

    /// Resolve an image and place it: between paragraph parts, after a
    /// heading, or as a block.
    pub(super) fn image_block(
        &mut self,
        src: &str,
        alt: &str,
        title: Option<&str>,
        wikilink: bool,
    ) {
        let resolved = (self.resolve)(&ImageRef {
            src,
            alt,
            title,
            wikilink,
        });
        let node = match resolved {
            Resolved::Src(url) if valid_image_src(&url) => {
                let mut attrs = json!({"src": url, "alt": alt});
                if let Some(title) = title {
                    attrs["title"] = title.into();
                }
                self.node("image", Some(attrs), Vec::new())
            }
            Resolved::Src(_) => self.missing(src),
            Resolved::Missing { reference } => self.missing(&reference),
        };
        match &mut self.sink {
            Some(Sink::Heading { after, gap, .. }) => {
                after.push(node);
                *gap = true;
            }
            Some(Sink::Paragraph { align, inlines }) => {
                let (align, inlines) = (*align, std::mem::take(inlines));
                self.emit_paragraph(align, inlines);
                self.push_block(node);
            }
            _ => {
                self.flush();
                self.push_block(node);
            }
        }
    }

    fn missing(&mut self, reference: &str) -> Value {
        let label = (self.opts.missing_label)(reference);
        let content = if label.is_empty() {
            Vec::new()
        } else {
            vec![self.text_node(label, &Marks::default())]
        };
        let p = self.paragraph(None, content);
        self.node("callout", Some(json!({"kind": "warning"})), vec![p])
    }

    pub(super) fn inline_html(&mut self, html: &str) {
        if self.image.is_some() {
            return;
        }
        if is_br(html) {
            self.hard_break();
        } else if let Some((src, alt)) = img_tag(html) {
            self.image_block(&src, &alt, None, false);
        } else {
            self.raw_html_removed += 1;
        }
    }
}

fn valid_image_src(src: &str) -> bool {
    link_kind(src) == Some(LinkKind::External) || parse_media_url(src).is_some()
}

/// `300` or `300x200`.
fn is_size(s: &str) -> bool {
    let s = s.trim();
    let mut parts = s.splitn(2, 'x');
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    parts.next().is_some_and(digits) && parts.next().is_none_or(digits)
}

/// `<br>`, `<br/>`, `<br />`, any case.
fn is_br(html: &str) -> bool {
    let h = html.trim().to_ascii_lowercase();
    h.strip_prefix("<br")
        .and_then(|r| r.strip_suffix('>'))
        .is_some_and(|r| matches!(r.trim(), "" | "/"))
}

/// `src` and `alt` of a string that is exactly one `<img …>` tag (with
/// surrounding whitespace); `None` for anything else.
pub(super) fn img_tag(html: &str) -> Option<(String, String)> {
    let h = html.trim();
    if !h.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("<img")) {
        return None;
    }
    let bytes = h.as_bytes();
    let mut i = 4;
    if !bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
    {
        return None;
    }
    let (mut src, mut alt) = (None, None);
    loop {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        match bytes.get(i) {
            None => return None,
            Some(b'>') => {
                return (i + 1 == bytes.len())
                    .then(|| src.map(|s| (s, alt.unwrap_or_default())))
                    .flatten();
            }
            _ => {}
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            if matches!(bytes[i], b'"' | b'\'' | b'<') {
                return None;
            }
            i += 1;
        }
        let name = h[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            match bytes.get(i) {
                Some(&q @ (b'"' | b'\'')) => {
                    let end = h[i + 1..].find(q as char)? + i + 1;
                    value = h[i + 1..end].to_string();
                    i = end + 1;
                }
                Some(_) => {
                    let start = i;
                    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                        if matches!(bytes[i], b'"' | b'\'' | b'<' | b'=' | b'`') {
                            return None;
                        }
                        i += 1;
                    }
                    value = h[start..i].to_string();
                }
                None => return None,
            }
        }
        let value = decode_entities(&value);
        match name.as_str() {
            "src" if src.is_none() => src = Some(value.trim().to_string()),
            "alt" if alt.is_none() => alt = Some(value),
            _ => {}
        }
    }
}

/// The few character references attribute values commonly carry.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
