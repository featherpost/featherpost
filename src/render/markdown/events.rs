//! pulldown-cmark events and tags, dispatched to the builder.

use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Tag, TagEnd};

use super::builder::{Builder, Frame, ImageFrame, Kind, Sink};
use super::images::img_tag;
use super::inline::{Inline, Marks};

const TASK_OPEN: &str = "☐ ";
const TASK_DONE: &str = "☑ ";

impl Builder<'_, '_> {
    pub(super) fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) | Event::InlineMath(t) | Event::DisplayMath(t) => self.text(&t),
            Event::Code(t) => {
                if let Some(img) = &mut self.image {
                    img.alt.push_str(&t);
                } else {
                    // The link is kept only to report it as dropped.
                    let marks = Marks {
                        code: true,
                        link: self.marks().link,
                        ..Marks::default()
                    };
                    self.push_inline(Inline::Text(t.to_string(), marks));
                }
            }
            Event::Html(h) => match &mut self.html_block {
                Some(buf) => buf.push_str(&h),
                None => self.raw_html_removed += 1,
            },
            Event::InlineHtml(h) => self.inline_html(&h),
            Event::FootnoteReference(label) => self.footnote_reference(&label),
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => self.hard_break(),
            Event::Rule => {
                self.flush();
                let hr = self.node("horizontalRule", None, Vec::new());
                self.push_block(hr);
            }
            Event::TaskListMarker(done) => {
                let marker = if done { TASK_DONE } else { TASK_OPEN };
                // Loose items give it inside their paragraph, tight items
                // before their text.
                if matches!(self.sink, Some(Sink::Paragraph { .. })) {
                    self.push_inline(Inline::Text(marker.to_string(), Marks::default()));
                } else {
                    self.pending_task = Some(marker);
                }
            }
        }
    }

    fn start(&mut self, tag: Tag) {
        if self.pending_task.is_some()
            && matches!(
                tag,
                Tag::Heading { .. }
                    | Tag::BlockQuote(_)
                    | Tag::CodeBlock(_)
                    | Tag::HtmlBlock
                    | Tag::List(_)
                    | Tag::Table(_)
            )
        {
            // A task item whose first block is not a paragraph: the marker
            // gets a paragraph of its own, in this item.
            self.open_paragraph();
            self.flush();
        }
        match tag {
            Tag::Paragraph => {
                self.flush();
                self.open_paragraph();
            }
            Tag::Heading { level, .. } => {
                self.flush();
                let removed = level == HeadingLevel::H1 && std::mem::take(&mut self.remove_h1);
                self.sink = Some(Sink::Heading {
                    level: self.level(level),
                    removed,
                    inlines: Vec::new(),
                    after: Vec::new(),
                    gap: false,
                });
            }
            Tag::BlockQuote(kind) => {
                self.flush();
                let kind = match kind {
                    None => Kind::Quote,
                    Some(BlockQuoteKind::Note | BlockQuoteKind::Important) => Kind::Callout("note"),
                    Some(BlockQuoteKind::Tip) => Kind::Callout("tip"),
                    Some(BlockQuoteKind::Warning | BlockQuoteKind::Caution) => {
                        Kind::Callout("warning")
                    }
                };
                self.open(kind, 1);
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .map(str::to_lowercase)
                        .filter(|l| valid_language(l)),
                    CodeBlockKind::Indented => None,
                };
                self.sink = Some(Sink::Code {
                    language,
                    text: String::new(),
                });
            }
            Tag::HtmlBlock => {
                self.flush();
                self.html_block = Some(String::new());
            }
            Tag::List(start) => {
                self.flush();
                self.open(start.map_or(Kind::Bullet, Kind::Ordered), 2);
            }
            Tag::Item => {
                self.flush();
                let in_list = matches!(self.top().kind, Kind::Bullet | Kind::Ordered(_));
                self.open_child(in_list, Kind::Item);
            }
            Tag::FootnoteDefinition(label) => {
                self.flush();
                // Its content ends up in an ordered list item at the top.
                let index = self.frames.len();
                self.frames.push(Frame {
                    kind: Kind::Footnote(label.to_lowercase()),
                    depth: 2,
                    target: index,
                    content: Vec::new(),
                });
            }
            Tag::Table(aligns) => {
                self.flush();
                self.open(Kind::Table(aligns), 3);
            }
            Tag::TableHead | Tag::TableRow => {
                let in_table = matches!(self.top().kind, Kind::Table(_));
                let header = matches!(tag, Tag::TableHead);
                self.open_child(in_table, Kind::Row { header, col: 0 });
            }
            Tag::TableCell => {
                let n = self.frames.len();
                let col = match self.frames[n - 1].kind {
                    Kind::Row { col, .. } if n >= 2 => Some(col),
                    _ => None,
                };
                let align = match (col, &self.frames[n.saturating_sub(2)].kind) {
                    (Some(col), Kind::Table(aligns)) => match aligns.get(col) {
                        Some(Alignment::Center) => Some("center"),
                        Some(Alignment::Right) => Some("right"),
                        _ => None,
                    },
                    _ => None,
                };
                let header = match &mut self.frames[n - 1].kind {
                    Kind::Row { header, col } => {
                        *col += 1;
                        Some(*header)
                    }
                    _ => None,
                };
                match header {
                    Some(header) => self.open_child(true, Kind::Cell { header, align }),
                    None => self.open_child(false, Kind::Skipped),
                }
            }
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Superscript | Tag::Subscript => {}
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => self.start_link(link_type, &dest_url),
            Tag::Image {
                link_type,
                dest_url,
                title,
                ..
            } => {
                if self.image_depth == 0 {
                    self.image = Some(ImageFrame {
                        link_type,
                        dest: dest_url.to_string(),
                        title: title.to_string(),
                        alt: String::new(),
                    });
                }
                self.image_depth += 1;
            }
            Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::MetadataBlock(_) => {
                self.flush();
                self.open_child(false, Kind::Skipped);
            }
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock => self.flush(),
            TagEnd::HtmlBlock => {
                let html = self.html_block.take().unwrap_or_default();
                match img_tag(&html) {
                    Some((src, alt)) => self.image_block(&src, &alt, None, false),
                    None if !html.trim().is_empty() => self.raw_html_removed += 1,
                    None => {}
                }
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Superscript | TagEnd::Subscript => {}
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image => {
                self.image_depth = self.image_depth.saturating_sub(1);
                if self.image_depth == 0
                    && let Some(img) = self.image.take()
                {
                    self.finish_image(img);
                }
            }
            TagEnd::BlockQuote(_)
            | TagEnd::List(_)
            | TagEnd::Item
            | TagEnd::FootnoteDefinition
            | TagEnd::Table
            | TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::TableCell
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::MetadataBlock(_) => self.close(),
        }
    }

    fn level(&self, level: HeadingLevel) -> u8 {
        let n = level as u8;
        match (self.shift, n) {
            (true, 1) => 2,
            (true, 2) => 3,
            (true, _) => 4,
            (false, 1 | 2) => 2,
            (false, 3) => 3,
            (false, _) => 4,
        }
    }
}

fn valid_language(l: &str) -> bool {
    (1..=20).contains(&l.len())
        && l.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'#' | b'-')
        })
}
