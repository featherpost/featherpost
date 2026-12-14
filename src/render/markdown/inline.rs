//! Inline content: text runs and their marks, the open paragraph, heading
//! or code block, links, bare URLs and footnote references.

use std::rc::Rc;

use pulldown_cmark::LinkType;
use serde_json::{Value, json};

use super::builder::{Builder, Kind, Sink};
use crate::render::doc::{self, LinkKind, link_kind};

/// `{"type":"hardBreak"},`
const HARD_BREAK_LEN: usize = 21;

/// Estimated JSON bytes of a text node: `{"type":"text","text":""},`, the
/// text and the marks.
pub(super) fn text_len(text: &str, marks: &Marks) -> usize {
    26 + text.len() + marks.json_len()
}

/// A link target the renderer keeps. Shared by every run of the link, so
/// a long URL is checked and compared once per link, not once per run.
#[derive(Debug)]
pub(super) struct Link {
    pub(super) href: String,
    pub(super) external: bool,
}

/// Marks of a text run. Serialised in the schema's order (link, bold,
/// italic, strike); `code` excludes every other mark.
#[derive(Debug, Clone, Default)]
pub(super) struct Marks {
    pub(super) link: Option<Rc<Link>>,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) strike: bool,
    pub(super) code: bool,
}

impl PartialEq for Marks {
    fn eq(&self, other: &Marks) -> bool {
        let link = match (&self.link, &other.link) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b) || a.href == b.href,
            (a, b) => a.is_none() && b.is_none(),
        };
        link && (self.bold, self.italic, self.strike, self.code)
            == (other.bold, other.italic, other.strike, other.code)
    }
}

impl Marks {
    pub(super) fn json(&self) -> Vec<Value> {
        if self.code {
            return vec![json!({"type": "code"})];
        }
        let mut out = Vec::new();
        if let Some(link) = &self.link {
            out.push(json!({"type": "link", "attrs": {"href": link.href}}));
        }
        for (on, name) in [
            (self.bold, "bold"),
            (self.italic, "italic"),
            (self.strike, "strike"),
        ] {
            if on {
                out.push(json!({"type": name}));
            }
        }
        out
    }

    /// Bytes `json` adds to a text node: `"marks":[…],` and each mark.
    fn json_len(&self) -> usize {
        if self.code {
            return 26;
        }
        let mut n = self.link.as_ref().map_or(0, |l| 37 + l.href.len());
        for (on, len) in [(self.bold, 16), (self.italic, 18), (self.strike, 18)] {
            if on {
                n += len;
            }
        }
        if n > 0 { n + 11 } else { 0 }
    }
}

#[derive(Debug)]
pub(super) enum Inline {
    Text(String, Marks),
    Break,
}

impl Builder<'_, '_> {
    pub(super) fn open_paragraph(&mut self) {
        let align = match self.top().kind {
            Kind::Cell { align, .. } => align,
            _ => None,
        };
        let mut inlines = Vec::new();
        if let Some(marker) = self.pending_task.take() {
            inlines.push(Inline::Text(marker.to_string(), Marks::default()));
        }
        self.sink = Some(Sink::Paragraph { align, inlines });
    }

    pub(super) fn marks(&self) -> Marks {
        Marks {
            link: self.links.last().cloned().flatten(),
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            code: false,
        }
    }

    pub(super) fn text(&mut self, text: &str) {
        if let Some(img) = &mut self.image {
            img.alt.push_str(text);
            return;
        }
        if let Some(Sink::Code { text: code, .. }) = &mut self.sink {
            code.push_str(text);
            return;
        }
        let marks = self.marks();
        self.push_inline(Inline::Text(text.to_string(), marks));
    }

    pub(super) fn hard_break(&mut self) {
        if let Some(img) = &mut self.image {
            img.alt.push(' ');
            return;
        }
        self.push_inline(Inline::Break);
    }

    pub(super) fn push_inline(&mut self, inline: Inline) {
        if matches!(self.sink, None | Some(Sink::Code { .. })) {
            self.flush();
            self.open_paragraph();
        }
        let (inlines, gap) = match &mut self.sink {
            Some(Sink::Paragraph { inlines, .. }) => (inlines, None),
            Some(Sink::Heading { inlines, gap, .. }) => (inlines, Some(gap)),
            _ => return,
        };
        let mut inline = inline;
        if let Some(gap) = gap
            && std::mem::take(gap)
            && let Inline::Text(text, _) = &mut inline
            && matches!(inlines.last(), Some(Inline::Text(prev, _)) if prev.ends_with(char::is_whitespace))
        {
            *text = text.trim_start().to_string();
        }
        let added = match (inlines.last_mut(), inline) {
            (_, Inline::Text(text, _)) if text.is_empty() => 0,
            (Some(Inline::Text(prev, prev_marks)), Inline::Text(text, marks))
                if *prev_marks == marks =>
            {
                prev.push_str(&text);
                text.len()
            }
            (_, inline) => {
                let len = match &inline {
                    Inline::Text(text, marks) => text_len(text, marks),
                    Inline::Break => HARD_BREAK_LEN,
                };
                inlines.push(inline);
                len
            }
        };
        self.pending += added;
    }

    /// Close the open paragraph, heading or code block.
    pub(super) fn flush(&mut self) {
        match self.sink.take() {
            None => {}
            Some(Sink::Paragraph { align, inlines }) => self.emit_paragraph(align, inlines),
            Some(Sink::Heading {
                level,
                removed,
                inlines,
                after,
                ..
            }) => {
                self.pending = 0;
                if !removed {
                    let content = self.inline_json(inlines);
                    if !content.is_empty() {
                        let h = self.node("heading", Some(json!({"level": level})), content);
                        self.push_block(h);
                    }
                }
                for node in after {
                    self.push_block(node);
                }
            }
            Some(Sink::Code { language, mut text }) => {
                if text.ends_with('\n') {
                    text.pop();
                }
                let content = if text.is_empty() {
                    Vec::new()
                } else {
                    vec![self.text_node(text, &Marks::default())]
                };
                let attrs = language.map(|l| json!({"language": l}));
                let node = self.node("codeBlock", attrs, content);
                self.push_block(node);
            }
        }
    }

    pub(super) fn emit_paragraph(&mut self, align: Option<&'static str>, inlines: Vec<Inline>) {
        self.pending = 0;
        let content = self.inline_json(inlines);
        if !content.is_empty() {
            let p = self.paragraph(align, content);
            self.push_block(p);
        }
    }

    /// Link bare URLs, trim the edges, drop empty runs, build the nodes.
    fn inline_json(&mut self, inlines: Vec<Inline>) -> Vec<Value> {
        let mut runs: Vec<Inline> = Vec::with_capacity(inlines.len());
        // What linking bare URLs adds to the estimate: two more text
        // nodes and a link mark per URL.
        let mut linked_len = 0;
        for inline in inlines {
            match inline {
                Inline::Text(text, marks) if !marks.code && marks.link.is_none() => {
                    let mut last = 0;
                    for (start, end) in bare_urls(&text) {
                        let url = &text[start..end];
                        linked_len += 2 * 26 + 48 + url.len();
                        if self.size + linked_len > doc::MAX_JSON_BYTES {
                            // Too long already: the caller refuses the file.
                            self.size += linked_len;
                            return Vec::new();
                        }
                        runs.push(Inline::Text(text[last..start].to_string(), marks.clone()));
                        let linked = Marks {
                            link: Some(Rc::new(Link {
                                href: url.to_string(),
                                external: true,
                            })),
                            ..marks.clone()
                        };
                        runs.push(Inline::Text(url.to_string(), linked));
                        last = end;
                    }
                    runs.push(Inline::Text(text[last..].to_string(), marks));
                }
                other => runs.push(other),
            }
        }
        if let Some(Inline::Text(text, marks)) = runs.first_mut()
            && !marks.code
        {
            *text = text.trim_start().to_string();
        }
        if let Some(Inline::Text(text, marks)) = runs.last_mut()
            && !marks.code
        {
            *text = text.trim_end().to_string();
        }
        let mut out = Vec::with_capacity(runs.len());
        for run in runs {
            match run {
                Inline::Text(text, _) if text.is_empty() => {}
                Inline::Text(text, marks) => {
                    // Links are listed where they end up in the document. A
                    // code span drops its link (code takes no other mark); a
                    // link that also marks other text is still external
                    // (`convert` removes it from the dropped list).
                    if let Some(link) = &marks.link {
                        let last = if marks.code {
                            &mut self.last_code
                        } else {
                            &mut self.last_external
                        };
                        if !last.as_ref().is_some_and(|l| Rc::ptr_eq(l, link)) {
                            *last = Some(link.clone());
                            if marks.code {
                                self.links_dropped.add(&link.href);
                            } else if link.external {
                                self.links_external.add(&link.href);
                            }
                        }
                    }
                    out.push(self.text_node(text, &marks));
                    if self.size > doc::MAX_JSON_BYTES {
                        // Too long already: the caller refuses the file.
                        break;
                    }
                }
                Inline::Break => out.push(self.node("hardBreak", None, Vec::new())),
            }
        }
        out
    }

    pub(super) fn start_link(&mut self, link_type: LinkType, dest: &str) {
        if self.image.is_some() {
            self.links.push(None);
            return;
        }
        let href = match link_type {
            LinkType::Email => format!("mailto:{dest}"),
            LinkType::WikiLink { .. } => {
                self.links_dropped.add(dest);
                self.links.push(None);
                return;
            }
            _ => dest.trim().to_string(),
        };
        match link_kind(&href) {
            Some(kind) => self.links.push(Some(Rc::new(Link {
                href,
                external: kind == LinkKind::External,
            }))),
            None => {
                self.links_dropped.add(dest);
                self.links.push(None);
            }
        }
    }

    pub(super) fn footnote_reference(&mut self, label: &str) {
        let key = label.to_lowercase();
        let text = if self.defined.contains(&key) {
            let next = self.footnote_numbers.len() + 1;
            let n = *self.footnote_numbers.entry(key.clone()).or_insert_with(|| {
                self.footnote_order.push(key);
                next
            });
            format!("[{n}]")
        } else {
            format!("[^{label}]")
        };
        self.text(&text);
    }
}

/// Byte ranges of bare `http(s)://` URLs: not glued to a word before,
/// ending at whitespace or `<`, without trailing `.,;:!?` or an unmatched
/// `)`.
fn bare_urls(text: &str) -> Vec<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(found) = lower[from..].find("http") {
        let start = from + found;
        let scheme = if lower[start..].starts_with("https://") {
            8
        } else if lower[start..].starts_with("http://") {
            7
        } else {
            from = start + 4;
            continue;
        };
        if text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            from = start + scheme;
            continue;
        }
        let body = start + scheme;
        let mut end = text[body..]
            .find(|c: char| c.is_whitespace() || c.is_control() || c == '<')
            .map_or(text.len(), |i| body + i);
        let url = &text[start..end];
        let (open, mut close) = (url.matches('(').count(), url.matches(')').count());
        while end > body {
            match text[..end].chars().next_back() {
                Some('.' | ',' | ';' | ':' | '!' | '?') => end -= 1,
                Some(')') if close > open => {
                    end -= 1;
                    close -= 1;
                }
                _ => break,
            }
        }
        if end > body && link_kind(&text[start..end]) == Some(LinkKind::External) {
            out.push((start, end));
        }
        from = end.max(body);
    }
    out
}
