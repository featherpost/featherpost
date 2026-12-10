//! Markdown to the editor's TipTap (ProseMirror) JSON, for the importer.
//!
//! Pure: the caller reads the file and decides what an image reference
//! points at ([`convert`]'s `resolve`). The output uses only the nodes and
//! marks of [`doc::NODES`]/[`doc::MARKS`] and goes through
//! [`doc::render`] like any other post, so nothing from the Markdown reaches
//! a page without the renderer's allow-list and the sanitiser.
//!
//! Flavour: CommonMark with tables, strikethrough, task lists, footnotes,
//! GFM alerts and Obsidian wikilinks. The mapping:
//!
//! | Markdown | JSON |
//! |---|---|
//! | paragraph | `paragraph` |
//! | heading | `heading`: a single h1 that is the first block becomes the title and is removed (unless the front matter has another title); then h1→2, h2→2, h3→3, h4–h6→4. With several h1, h1→2, h2→3, h3+→4 |
//! | emphasis, strong, strikethrough, inline code | marks `italic`, `bold`, `strike`, `code` (alone) |
//! | link, autolink, reference link, bare `http(s)://` | mark `link` when [`doc`] would keep the target; else the text only (listed in `links_dropped`) |
//! | soft / hard break, `<br>` | a space / `hardBreak` |
//! | block quote; alert `[!NOTE]` … `[!CAUTION]` | `blockquote`; `callout` note, tip, note, warning, warning |
//! | lists, task items | `bulletList`/`orderedList` (`start`) of `listItem`s that start with a paragraph; `☐ `/`☑ ` before a task's text |
//! | code block | `codeBlock` (`language`: the info string's first word, lower-cased, if valid) |
//! | thematic break | `horizontalRule` |
//! | table | `table` > `tableRow` > `tableHeader` (first row) / `tableCell`, each with a paragraph; centre/right alignment as `textAlign` |
//! | image, `![[file]]`, a lone `<img>` | block `image` (the paragraph is split around it; out of headings after them); a missing image is a warning `callout` |
//! | footnotes | `[n]` in the text; definitions in an `orderedList` after a `horizontalRule` at the end |
//! | other HTML | dropped and counted |
//! | `[[Note]]` | its text |
//!
//! Containers nested deeper than [`MAX_BLOCK_DEPTH`] are flattened into the
//! deepest one allowed.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, LinkType,
    Options as ParseOptions, Parser, Tag, TagEnd,
};
use serde_json::{Map, Value, json};
use unicode_normalization::{UnicodeNormalization, is_nfc};

use crate::render::doc::{self, LinkKind, link_kind};
use crate::render::front_matter::{self, FrontMatter};
use crate::render::media_url::parse_media_url;

/// Largest Markdown file converted. pulldown-cmark builds its whole event
/// tree first (about 48 bytes a node, in a doubling `Vec`): at 512 KiB of
/// dense inline markup that peaks near 72 MiB.
pub const MD_FILE_MAX: usize = 512 * 1024;
/// Deepest container nesting (quotes, callouts, lists and their items,
/// tables, rows and cells each count one).
pub const MAX_BLOCK_DEPTH: usize = 20;

const TASK_OPEN: &str = "☐ ";
const TASK_DONE: &str = "☑ ";

/// An image reference as written, for the caller to resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageRef<'a> {
    /// The destination as written (`![](src)`, `![[src]]`, `<img src>`),
    /// with Markdown escapes and entities decoded.
    pub src: &'a str,
    pub alt: &'a str,
    pub title: Option<&'a str>,
    /// `![[…]]`: matched by file name anywhere in the bundle.
    pub wikilink: bool,
}

/// What the caller made of an image reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// The image's URL: `http(s)://…` or a stored media URL. Anything else
    /// is treated as missing.
    Src(String),
    /// Shown as a warning callout holding `missing_label(reference)`.
    Missing { reference: String },
}

pub struct Options<'a> {
    /// "Missing image: {path}" in the admin's language.
    pub missing_label: &'a dyn Fn(&str) -> String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Converted {
    /// TipTap JSON, root `{"type":"doc"}`.
    pub doc: Value,
    /// The front matter title, else the single leading h1 (removed from
    /// the body); not cut to length.
    pub title: Option<String>,
    pub front: FrontMatter,
    /// `http(s)` link targets, without duplicates, in order of first use.
    pub links_external: Vec<String>,
    /// Link targets dropped (relative, other schemes, wikilinks) whose
    /// text was kept, without duplicates.
    pub links_dropped: Vec<String>,
    /// Raw HTML tags, comments and blocks dropped.
    pub raw_html_removed: u32,
    /// The file was not valid UTF-8; bad bytes became U+FFFD.
    pub invalid_utf8: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MarkdownError {
    /// The input is over [`MD_FILE_MAX`].
    #[error("Markdown file too large")]
    TooLarge,
    /// The JSON would be over [`doc::MAX_JSON_BYTES`].
    #[error("document too long")]
    TooLong,
}

fn parse_options() -> ParseOptions {
    ParseOptions::ENABLE_TABLES
        | ParseOptions::ENABLE_STRIKETHROUGH
        | ParseOptions::ENABLE_TASKLISTS
        | ParseOptions::ENABLE_FOOTNOTES
        | ParseOptions::ENABLE_GFM
        | ParseOptions::ENABLE_WIKILINKS
}

/// Convert a Markdown file. `resolve` is called once per image, in
/// document order.
pub fn convert(
    md: &[u8],
    resolve: &mut dyn FnMut(&ImageRef) -> Resolved,
    opts: &Options,
) -> Result<Converted, MarkdownError> {
    if md.len() > MD_FILE_MAX {
        return Err(MarkdownError::TooLarge);
    }
    let decoded = String::from_utf8_lossy(md);
    let invalid_utf8 = matches!(decoded, std::borrow::Cow::Owned(_));
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    let text: std::borrow::Cow<str> = if is_nfc(text) {
        text.into()
    } else {
        text.nfc().collect::<String>().into()
    };
    let (front, body) = front_matter::split(&text);

    let scan = Scan::new(body);
    let h1_title = (scan.h1s == 1 && scan.first_is_h1)
        .then(|| one_line(&scan.h1_text))
        .filter(|t| !t.is_empty());
    let remove_h1 = match (&h1_title, &front.title) {
        (Some(h1), Some(fm)) => one_line(fm) == *h1,
        (h1, _) => h1.is_some(),
    };
    let title = front
        .title
        .clone()
        .or_else(|| h1_title.filter(|_| remove_h1));

    let mut b = Builder::new(resolve, opts, scan.defined, scan.h1s >= 2, remove_h1);
    for event in Parser::new_ext(body, parse_options()) {
        b.event(event);
        if b.size + b.pending > doc::MAX_JSON_BYTES {
            return Err(MarkdownError::TooLong);
        }
    }
    let doc = b.finish();
    if b.size > doc::MAX_JSON_BYTES
        || serde_json::to_string(&doc).map_or(true, |s| s.len() > doc::MAX_JSON_BYTES)
    {
        return Err(MarkdownError::TooLong);
    }
    let external = b.links_external;
    let mut dropped = b.links_dropped.list;
    dropped.retain(|href| !external.seen.contains(href));
    Ok(Converted {
        doc,
        title,
        front,
        links_external: external.list,
        links_dropped: dropped,
        raw_html_removed: b.raw_html_removed,
        invalid_utf8,
    })
}

/// `{"type":"hardBreak"},`
const HARD_BREAK_LEN: usize = 21;

/// Estimated JSON bytes of a text node: `{"type":"text","text":""},`, the
/// text and the marks.
fn text_len(text: &str, marks: &Marks) -> usize {
    26 + text.len() + marks.json_len()
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the builder must know before it starts: the h1 count, whether the
/// first block is an h1 (and its text), the footnote labels defined.
#[derive(Default)]
struct Scan {
    h1s: usize,
    first_is_h1: bool,
    h1_text: String,
    defined: HashSet<String>,
}

impl Scan {
    fn new(body: &str) -> Scan {
        let mut scan = Scan::default();
        let (mut nesting, mut decided, mut in_title, mut in_image) = (0usize, false, false, 0usize);
        let mut html: Option<String> = None;
        for event in Parser::new_ext(body, parse_options()) {
            match event {
                Event::Start(tag) => {
                    if nesting == 0 && !decided {
                        match &tag {
                            Tag::HtmlBlock => html = Some(String::new()),
                            // Moved to the end of the document.
                            Tag::FootnoteDefinition(_) => {}
                            Tag::Heading {
                                level: HeadingLevel::H1,
                                ..
                            } => {
                                decided = true;
                                scan.first_is_h1 = true;
                                in_title = true;
                            }
                            _ => decided = true,
                        }
                    }
                    match tag {
                        Tag::Heading {
                            level: HeadingLevel::H1,
                            ..
                        } => scan.h1s += 1,
                        Tag::FootnoteDefinition(label) => {
                            scan.defined.insert(label.to_lowercase());
                        }
                        Tag::Image { .. } if in_title => in_image += 1,
                        _ => {}
                    }
                    nesting += 1;
                }
                Event::End(tag) => {
                    nesting = nesting.saturating_sub(1);
                    match tag {
                        TagEnd::Image if in_title => in_image = in_image.saturating_sub(1),
                        TagEnd::Heading(_) if nesting == 0 => in_title = false,
                        TagEnd::HtmlBlock if nesting == 0 => {
                            // A dropped HTML block does not count as the first
                            // block; a lone `<img>` does.
                            if html.take().is_some_and(|h| img_tag(&h).is_some()) {
                                decided = true;
                            }
                        }
                        _ => {}
                    }
                }
                Event::Text(t) | Event::Code(t) if in_title && in_image == 0 => {
                    scan.h1_text.push_str(&t);
                }
                Event::SoftBreak | Event::HardBreak if in_title && in_image == 0 => {
                    scan.h1_text.push(' ');
                }
                Event::Html(h) => {
                    if let Some(buf) = html.as_mut() {
                        buf.push_str(&h);
                    }
                }
                _ => {}
            }
        }
        scan
    }
}

/// A link target the renderer keeps. Shared by every run of the link, so
/// a long URL is checked and compared once per link, not once per run.
#[derive(Debug)]
struct Link {
    href: String,
    external: bool,
}

/// Marks of a text run. Serialised in the schema's order (link, bold,
/// italic, strike); `code` excludes every other mark.
#[derive(Debug, Clone, Default)]
struct Marks {
    link: Option<Rc<Link>>,
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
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
    fn json(&self) -> Vec<Value> {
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
enum Inline {
    Text(String, Marks),
    Break,
}

/// The block that is collecting inline content.
enum Sink {
    Paragraph {
        align: Option<&'static str>,
        inlines: Vec<Inline>,
    },
    Heading {
        level: u8,
        removed: bool,
        inlines: Vec<Inline>,
        /// Images moved after the heading.
        after: Vec<Value>,
        /// An image was just taken out: the next text drops its leading
        /// space when the text before ends with one.
        gap: bool,
    },
    Code {
        language: Option<String>,
        text: String,
    },
}

#[derive(Debug)]
enum Kind {
    Doc,
    Quote,
    Callout(&'static str),
    Bullet,
    Ordered(u64),
    Item,
    Table(Vec<Alignment>),
    Row {
        header: bool,
        col: usize,
    },
    Cell {
        header: bool,
        align: Option<&'static str>,
    },
    Footnote(String),
    /// Flattened (too deep) or not a container of ours: its content goes
    /// to `target`.
    Skipped,
}

struct Frame {
    kind: Kind,
    /// Container depth at and including this frame.
    depth: usize,
    /// The frame that receives blocks pushed while this one is on top.
    target: usize,
    content: Vec<Value>,
}

struct ImageFrame {
    link_type: LinkType,
    dest: String,
    title: String,
    alt: String,
}

struct Builder<'r, 'o> {
    resolve: &'r mut dyn FnMut(&ImageRef) -> Resolved,
    opts: &'o Options<'o>,
    frames: Vec<Frame>,
    sink: Option<Sink>,
    bold: usize,
    italic: usize,
    strike: usize,
    links: Vec<Option<Rc<Link>>>,
    image: Option<ImageFrame>,
    image_depth: usize,
    html_block: Option<String>,
    pending_task: Option<&'static str>,
    shift: bool,
    remove_h1: bool,
    defined: HashSet<String>,
    footnote_numbers: HashMap<String, usize>,
    footnote_order: Vec<String>,
    /// Definition bodies by label, first definition wins.
    footnote_defs: HashMap<String, Vec<Value>>,
    /// Labels in definition order.
    footnote_defined_order: Vec<String>,
    /// An estimate of the JSON size of the nodes built so far (escapes
    /// not counted).
    size: usize,
    /// The same estimate for the inline content buffered in `sink`, not
    /// yet built: counted as it arrives, so one long paragraph is refused
    /// before it is held whole.
    pending: usize,
    links_external: Unique,
    links_dropped: Unique,
    /// The links last listed as external and as lost to a code span, to
    /// list each link once, not once per run.
    last_external: Option<Rc<Link>>,
    last_code: Option<Rc<Link>>,
    raw_html_removed: u32,
}

impl<'r, 'o> Builder<'r, 'o> {
    fn new(
        resolve: &'r mut dyn FnMut(&ImageRef) -> Resolved,
        opts: &'o Options<'o>,
        defined: HashSet<String>,
        shift: bool,
        remove_h1: bool,
    ) -> Self {
        Builder {
            resolve,
            opts,
            frames: vec![Frame {
                kind: Kind::Doc,
                depth: 0,
                target: 0,
                content: Vec::new(),
            }],
            sink: None,
            bold: 0,
            italic: 0,
            strike: 0,
            links: Vec::new(),
            image: None,
            image_depth: 0,
            html_block: None,
            pending_task: None,
            shift,
            remove_h1,
            defined,
            footnote_numbers: HashMap::new(),
            footnote_order: Vec::new(),
            footnote_defs: HashMap::new(),
            footnote_defined_order: Vec::new(),
            size: 0,
            pending: 0,
            links_external: Unique::default(),
            links_dropped: Unique::default(),
            last_external: None,
            last_code: None,
            raw_html_removed: 0,
        }
    }

    // ---- node construction (counted towards the size bound) ----

    fn node(&mut self, ty: &str, attrs: Option<Value>, content: Vec<Value>) -> Value {
        // `{"type":""},` plus the name, `"attrs":…,` and `"content":[]`.
        self.size += 12 + ty.len();
        let mut m = Map::new();
        m.insert("type".into(), ty.into());
        if let Some(a) = attrs {
            self.size += 9 + a.to_string().len();
            m.insert("attrs".into(), a);
        }
        if !content.is_empty() {
            self.size += 12;
            m.insert("content".into(), Value::Array(content));
        }
        Value::Object(m)
    }

    fn text_node(&mut self, text: String, marks: &Marks) -> Value {
        self.size += text_len(&text, marks);
        let mut m = Map::new();
        m.insert("type".into(), "text".into());
        m.insert("text".into(), text.into());
        let marks = marks.json();
        if !marks.is_empty() {
            m.insert("marks".into(), Value::Array(marks));
        }
        Value::Object(m)
    }

    fn paragraph(&mut self, align: Option<&'static str>, content: Vec<Value>) -> Value {
        let attrs = align.map(|a| json!({"textAlign": a}));
        self.node("paragraph", attrs, content)
    }

    // ---- events ----

    fn event(&mut self, event: Event) {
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

    // ---- containers ----

    fn top(&self) -> &Frame {
        self.frames.last().expect("the doc frame stays")
    }

    /// Open a container that needs `need` levels (itself and the children
    /// it must have), or flatten it when they do not fit.
    fn open(&mut self, kind: Kind, need: usize) {
        let fits = self.top().depth + need <= MAX_BLOCK_DEPTH;
        self.open_child(fits, kind);
    }

    /// Open `kind` when `real`, else a skipped frame.
    fn open_child(&mut self, real: bool, kind: Kind) {
        let (depth, target) = (self.top().depth, self.top().target);
        let index = self.frames.len();
        self.frames.push(if real {
            Frame {
                kind,
                depth: depth + 1,
                target: index,
                content: Vec::new(),
            }
        } else {
            Frame {
                kind: Kind::Skipped,
                depth,
                target,
                content: Vec::new(),
            }
        });
    }

    fn push_block(&mut self, node: Value) {
        let target = self.top().target;
        self.frames[target].content.push(node);
    }

    fn close(&mut self) {
        self.flush();
        if self.frames.len() < 2 {
            return;
        }
        let frame = self.frames.pop().expect("checked");
        let mut content = frame.content;
        let node = match frame.kind {
            Kind::Doc | Kind::Skipped => {
                if matches!(frame.kind, Kind::Skipped) {
                    self.pending_task = None;
                }
                return;
            }
            Kind::Quote => {
                self.non_empty(&mut content, None);
                self.node("blockquote", None, content)
            }
            Kind::Callout(kind) => {
                self.non_empty(&mut content, None);
                self.node("callout", Some(json!({"kind": kind})), content)
            }
            Kind::Bullet => self.node("bulletList", None, content),
            Kind::Ordered(start) => {
                self.node("orderedList", Some(json!({"start": start})), content)
            }
            Kind::Item => {
                self.list_item_content(&mut content);
                self.node("listItem", None, content)
            }
            Kind::Table(_) => self.node("table", None, content),
            Kind::Row { .. } => self.node("tableRow", None, content),
            Kind::Cell { header, align } => {
                self.non_empty(&mut content, align);
                let ty = if header { "tableHeader" } else { "tableCell" };
                self.node(ty, None, content)
            }
            Kind::Footnote(label) => {
                if let std::collections::hash_map::Entry::Vacant(e) =
                    self.footnote_defs.entry(label)
                {
                    self.footnote_defined_order.push(e.key().clone());
                    e.insert(content);
                }
                return;
            }
        };
        self.push_block(node);
    }

    /// Containers that need a block get an empty paragraph.
    fn non_empty(&mut self, content: &mut Vec<Value>, align: Option<&'static str>) {
        if content.is_empty() {
            let p = self.paragraph(align, Vec::new());
            content.push(p);
        }
    }

    /// `paragraph block*`: a task marker that found no paragraph, or an
    /// empty paragraph, goes first when needed.
    fn list_item_content(&mut self, content: &mut Vec<Value>) {
        if let Some(marker) = self.pending_task.take() {
            let text = self.text_node(marker.trim_end().to_string(), &Marks::default());
            let p = self.paragraph(None, vec![text]);
            content.insert(0, p);
        }
        if content.first().and_then(|n| n["type"].as_str()) != Some("paragraph") {
            let p = self.paragraph(None, Vec::new());
            content.insert(0, p);
        }
    }

    // ---- inline content ----

    fn open_paragraph(&mut self) {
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

    fn marks(&self) -> Marks {
        Marks {
            link: self.links.last().cloned().flatten(),
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            code: false,
        }
    }

    fn text(&mut self, text: &str) {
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

    fn hard_break(&mut self) {
        if let Some(img) = &mut self.image {
            img.alt.push(' ');
            return;
        }
        self.push_inline(Inline::Break);
    }

    fn push_inline(&mut self, inline: Inline) {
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
    fn flush(&mut self) {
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

    fn emit_paragraph(&mut self, align: Option<&'static str>, inlines: Vec<Inline>) {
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

    // ---- links, images, HTML, footnotes ----

    fn start_link(&mut self, link_type: LinkType, dest: &str) {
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

    fn finish_image(&mut self, img: ImageFrame) {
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
    fn image_block(&mut self, src: &str, alt: &str, title: Option<&str>, wikilink: bool) {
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

    fn inline_html(&mut self, html: &str) {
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

    fn footnote_reference(&mut self, label: &str) {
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

    fn finish(&mut self) -> Value {
        self.flush();
        while self.frames.len() > 1 {
            self.close();
        }
        let mut content = std::mem::take(&mut self.frames[0].content);
        let mut defs = std::mem::take(&mut self.footnote_defs);
        let mut order = std::mem::take(&mut self.footnote_order);
        for label in std::mem::take(&mut self.footnote_defined_order) {
            if !self.footnote_numbers.contains_key(&label) {
                order.push(label);
            }
        }
        let mut items = Vec::new();
        for label in order {
            if let Some(mut body) = defs.remove(&label) {
                self.list_item_content(&mut body);
                items.push(self.node("listItem", None, body));
            }
        }
        if !items.is_empty() {
            content.push(self.node("horizontalRule", None, Vec::new()));
            content.push(self.node("orderedList", Some(json!({"start": 1})), items));
        }
        if content.is_empty() {
            content.push(self.paragraph(None, Vec::new()));
        }
        json!({"type": "doc", "content": content})
    }
}

/// Strings without duplicates, in order of first appearance.
#[derive(Default)]
struct Unique {
    list: Vec<String>,
    seen: HashSet<String>,
}

impl Unique {
    fn add(&mut self, item: &str) {
        if !item.is_empty() && !self.seen.contains(item) {
            self.seen.insert(item.to_string());
            self.list.push(item.to_string());
        }
    }
}

fn valid_language(l: &str) -> bool {
    (1..=20).contains(&l.len())
        && l.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'#' | b'-')
        })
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
fn img_tag(html: &str) -> Option<(String, String)> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const SHA: &str = "ab00000000000000000000000000000000000000000000000000000000000000";

    fn stored() -> String {
        format!("/media/ab/{SHA}.png")
    }

    /// Remote URLs stay; names containing "missing" are missing; anything
    /// else is stored.
    fn test_resolve(img: &ImageRef) -> Resolved {
        if img.src.starts_with("http") || img.src.starts_with("bad:") {
            Resolved::Src(img.src.to_string())
        } else if img.src.contains("missing") {
            Resolved::Missing {
                reference: img.src.to_string(),
            }
        } else {
            Resolved::Src(stored())
        }
    }

    fn label(path: &str) -> String {
        format!("Missing image: {path}")
    }

    fn conv_bytes(md: &[u8]) -> Result<Converted, MarkdownError> {
        convert(
            md,
            &mut test_resolve,
            &Options {
                missing_label: &label,
            },
        )
    }

    fn conv(md: &str) -> Converted {
        conv_bytes(md.as_bytes()).unwrap()
    }

    /// The top-level blocks.
    fn blocks(md: &str) -> Value {
        conv(md).doc["content"].clone()
    }

    fn t(s: &str) -> Value {
        json!({"type": "text", "text": s})
    }
    fn tm(s: &str, marks: Value) -> Value {
        json!({"type": "text", "text": s, "marks": marks})
    }
    fn p(content: Value) -> Value {
        json!({"type": "paragraph", "content": content})
    }
    fn empty_p() -> Value {
        json!({"type": "paragraph"})
    }
    fn h(level: u8, s: &str) -> Value {
        json!({"type": "heading", "attrs": {"level": level}, "content": [t(s)]})
    }
    fn link(href: &str) -> Value {
        json!({"type": "link", "attrs": {"href": href}})
    }
    fn img(src: &str, alt: &str) -> Value {
        json!({"type": "image", "attrs": {"src": src, "alt": alt}})
    }
    fn missing(path: &str) -> Value {
        json!({"type": "callout", "attrs": {"kind": "warning"}, "content": [p(json!([t(&label(path))]))]})
    }
    fn li(content: Value) -> Value {
        json!({"type": "listItem", "content": content})
    }

    #[test]
    fn paragraphs() {
        assert_eq!(
            blocks("one\n\ntwo"),
            json!([p(json!([t("one")])), p(json!([t("two")]))])
        );
        assert_eq!(blocks(""), json!([empty_p()]));
    }

    #[test]
    fn single_leading_h1_becomes_the_title() {
        let c = conv("# The *title*\n\n## A\n\n### B\n\n#### C\n\n##### D\n\n###### E");
        assert_eq!(c.title.as_deref(), Some("The title"));
        assert_eq!(
            c.doc["content"],
            json!([h(2, "A"), h(3, "B"), h(4, "C"), h(4, "D"), h(4, "E")])
        );
        let c = conv("Title\n=====\n\ntext");
        assert_eq!(c.title.as_deref(), Some("Title"));
        assert_eq!(c.doc["content"], json!([p(json!([t("text")]))]));
    }

    #[test]
    fn h1_not_first_or_no_h1_keeps_levels() {
        let c = conv("intro\n\n# One\n\n## Two");
        assert_eq!(c.title, None);
        assert_eq!(
            c.doc["content"],
            json!([p(json!([t("intro")])), h(2, "One"), h(2, "Two")])
        );
        let c = conv("## Two\n\n### Three");
        assert_eq!(c.title, None);
        assert_eq!(c.doc["content"], json!([h(2, "Two"), h(3, "Three")]));
    }

    #[test]
    fn several_h1_shift_every_level() {
        let c = conv("# A\n\n## B\n\n# C\n\n### D\n\n#### E");
        assert_eq!(c.title, None);
        assert_eq!(
            c.doc["content"],
            json!([h(2, "A"), h(3, "B"), h(2, "C"), h(4, "D"), h(4, "E")])
        );
    }

    #[test]
    fn front_matter_title_wins_and_a_different_h1_stays() {
        let c = conv("---\ntitle: Front\n---\n# Other\n\ntext");
        assert_eq!(c.title.as_deref(), Some("Front"));
        assert_eq!(c.front.title.as_deref(), Some("Front"));
        assert_eq!(c.doc["content"][0], h(2, "Other"));
        let c = conv("---\ntitle: Same  Title\n---\n# Same Title\n\ntext");
        // Front matter titles are on one line.
        assert_eq!(c.title.as_deref(), Some("Same Title"));
        assert_eq!(c.doc["content"], json!([p(json!([t("text")]))]));
    }

    #[test]
    fn emphasis_strong_strike_in_fixed_order() {
        assert_eq!(
            blocks("*i* **b** ~~s~~ ***[x](https://a.b/)***"),
            json!([p(json!([
                tm("i", json!([{"type": "italic"}])),
                t(" "),
                tm("b", json!([{"type": "bold"}])),
                t(" "),
                tm("s", json!([{"type": "strike"}])),
                t(" "),
                tm(
                    "x",
                    json!([link("https://a.b/"), {"type": "bold"}, {"type": "italic"}])
                ),
            ]))])
        );
    }

    #[test]
    fn a_code_span_drops_its_link() {
        let c = conv("[`c`](https://x.y/c) [d](https://x.y/d)");
        assert_eq!(
            c.doc["content"][0]["content"][0],
            tm("c", json!([{"type": "code"}]))
        );
        assert_eq!(c.links_dropped, ["https://x.y/c"]);
        assert_eq!(c.links_external, ["https://x.y/d"]);
        // A link that keeps its mark on other text is external, not dropped.
        let c = conv(
            "[`foo` bar](https://x.example/) [`e`](https://x.y/e) [`c`](https://x.y/c) [c](https://x.y/c)",
        );
        assert_eq!(c.links_external, ["https://x.example/", "https://x.y/c"]);
        assert_eq!(c.links_dropped, ["https://x.y/e"]);
    }

    #[test]
    fn inline_code_is_alone() {
        assert_eq!(
            blocks("**a `c` b**"),
            json!([p(json!([
                tm("a ", json!([{"type": "bold"}])),
                tm("c", json!([{"type": "code"}])),
                tm(" b", json!([{"type": "bold"}])),
            ]))])
        );
    }

    #[test]
    fn link_targets_follow_the_renderer() {
        let c = conv(
            "[a](https://x.y/a) [b](mailto:m@x.y) [c](/posts/c) [d](#top) [e][ref] <https://x.y/f> <m@x.y> \
             [g](other.md) [h](javascript:alert(1)) [i](https://x.y/a)\n\n[ref]: http://x.y/e",
        );
        let content = &c.doc["content"][0]["content"];
        let linked: Vec<(&str, &str)> = content
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| {
                Some((
                    n["text"].as_str()?,
                    n["marks"][0]["attrs"]["href"].as_str()?,
                ))
            })
            .collect();
        assert_eq!(
            linked,
            [
                ("a", "https://x.y/a"),
                ("b", "mailto:m@x.y"),
                ("c", "/posts/c"),
                ("d", "#top"),
                ("e", "http://x.y/e"),
                ("https://x.y/f", "https://x.y/f"),
                ("m@x.y", "mailto:m@x.y"),
                ("i", "https://x.y/a"),
            ]
        );
        assert!(
            content.to_string().contains(r#""text":" g h ""#),
            "{content}"
        );
        assert_eq!(
            c.links_external,
            ["https://x.y/a", "http://x.y/e", "https://x.y/f"]
        );
        assert_eq!(c.links_dropped, ["other.md", "javascript:alert(1)"]);
    }

    #[test]
    fn bare_urls_are_linked() {
        let c = conv(
            "See https://x.y/a, (https://x.y/b) https://en.x.y/F_(b). \
             `https://x.y/code` [l](https://x.y/l) xhttps://x.y/no http://",
        );
        let content = c.doc["content"][0]["content"].as_array().unwrap().clone();
        let hrefs: Vec<&str> = content
            .iter()
            .filter_map(|n| n["marks"][0]["attrs"]["href"].as_str())
            .collect();
        assert_eq!(
            hrefs,
            [
                "https://x.y/a",
                "https://x.y/b",
                "https://en.x.y/F_(b)",
                "https://x.y/l"
            ]
        );
        assert_eq!(content[0], t("See "));
        assert_eq!(content[2], t(", ("));
        assert_eq!(
            c.links_external,
            [
                "https://x.y/a",
                "https://x.y/b",
                "https://en.x.y/F_(b)",
                "https://x.y/l"
            ]
        );
        // In a heading too.
        let c = conv("## Go https://x.y/h");
        assert_eq!(
            c.doc["content"][0]["content"][1]["marks"][0],
            link("https://x.y/h")
        );
    }

    #[test]
    fn soft_and_hard_breaks() {
        assert_eq!(
            blocks("a\nb  \nc\\\nd"),
            json!([p(
                json!([t("a b"), {"type": "hardBreak"}, t("c"), {"type": "hardBreak"}, t("d")])
            )])
        );
    }

    #[test]
    fn block_quotes() {
        assert_eq!(
            blocks("> a\n>\n> b"),
            json!([{"type": "blockquote", "content": [p(json!([t("a")])), p(json!([t("b")]))]}])
        );
        assert_eq!(
            blocks(">"),
            json!([{"type": "blockquote", "content": [empty_p()]}])
        );
    }

    #[test]
    fn alerts_become_callouts() {
        for (tag, kind) in [
            ("NOTE", "note"),
            ("tip", "tip"),
            ("IMPORTANT", "note"),
            ("WARNING", "warning"),
            ("CAUTION", "warning"),
        ] {
            assert_eq!(
                blocks(&format!("> [!{tag}]\n> body")),
                json!([{"type": "callout", "attrs": {"kind": kind}, "content": [p(json!([t("body")]))]}]),
                "{tag}"
            );
        }
        assert_eq!(
            blocks("> [!NOTE]"),
            json!([{"type": "callout", "attrs": {"kind": "note"}, "content": [empty_p()]}])
        );
    }

    #[test]
    fn lists() {
        assert_eq!(
            blocks("- a\n- b\n  - c\n\n3. x\n4. y"),
            json!([
                {"type": "bulletList", "content": [
                    li(json!([p(json!([t("a")]))])),
                    li(json!([p(json!([t("b")])), {"type": "bulletList", "content": [li(json!([p(json!([t("c")]))]))]}])),
                ]},
                {"type": "orderedList", "attrs": {"start": 3}, "content": [
                    li(json!([p(json!([t("x")]))])),
                    li(json!([p(json!([t("y")]))])),
                ]},
            ])
        );
        assert_eq!(
            blocks("1. a\n\n   b"),
            json!([{"type": "orderedList", "attrs": {"start": 1}, "content": [
                li(json!([p(json!([t("a")])), p(json!([t("b")]))]))
            ]}])
        );
    }

    #[test]
    fn list_items_start_with_a_paragraph() {
        assert_eq!(
            blocks("- ```\n  code\n  ```\n-\n- > q"),
            json!([{"type": "bulletList", "content": [
                li(json!([empty_p(), {"type": "codeBlock", "content": [t("code")]}])),
                li(json!([empty_p()])),
                li(json!([empty_p(), {"type": "blockquote", "content": [p(json!([t("q")]))]}])),
            ]}])
        );
    }

    #[test]
    fn task_items_get_box_markers() {
        assert_eq!(
            blocks("- [ ] todo\n- [x] done\n\n1. [X] loose\n\n2. [ ] two"),
            json!([
                {"type": "bulletList", "content": [
                    li(json!([p(json!([t("☐ todo")]))])),
                    li(json!([p(json!([t("☑ done")]))])),
                ]},
                {"type": "orderedList", "attrs": {"start": 1}, "content": [
                    li(json!([p(json!([t("☑ loose")]))])),
                    li(json!([p(json!([t("☐ two")]))])),
                ]},
            ])
        );
    }

    #[test]
    fn task_marker_stays_in_its_item() {
        assert_eq!(
            blocks("- [ ] \n  - sub"),
            json!([{"type": "bulletList", "content": [
                li(json!([p(json!([t("☐")])), {"type": "bulletList", "content": [li(json!([p(json!([t("sub")]))]))]}])),
            ]}])
        );
    }

    #[test]
    fn code_blocks() {
        assert_eq!(
            blocks(
                "```Rust ignore\nfn a() {}\n\n```\n\n```{weird}\nx\n```\n\n    indented\n\n```\n```"
            ),
            json!([
                {"type": "codeBlock", "attrs": {"language": "rust"}, "content": [t("fn a() {}\n")]},
                {"type": "codeBlock", "content": [t("x")]},
                {"type": "codeBlock", "content": [t("indented")]},
                {"type": "codeBlock"},
            ])
        );
    }

    #[test]
    fn thematic_break() {
        assert_eq!(
            blocks("a\n\n---\n\nb"),
            json!([p(json!([t("a")])), {"type": "horizontalRule"}, p(json!([t("b")]))])
        );
    }

    #[test]
    fn tables() {
        let cell = |ty: &str, para: Value| json!({"type": ty, "content": [para]});
        let aligned = |a: &str, content: Value| {
            let mut v = json!({"type": "paragraph", "attrs": {"textAlign": a}});
            if content != json!([]) {
                v["content"] = content;
            }
            v
        };
        assert_eq!(
            blocks("| a | b | c |\n|:--|:-:|--:|\n| 1 | **2** |   |"),
            json!([{"type": "table", "content": [
                {"type": "tableRow", "content": [
                    cell("tableHeader", p(json!([t("a")]))),
                    cell("tableHeader", aligned("center", json!([t("b")]))),
                    cell("tableHeader", aligned("right", json!([t("c")]))),
                ]},
                {"type": "tableRow", "content": [
                    cell("tableCell", p(json!([t("1")]))),
                    cell("tableCell", aligned("center", json!([tm("2", json!([{"type": "bold"}]))]))),
                    cell("tableCell", aligned("right", json!([]))),
                ]},
            ]}])
        );
    }

    #[test]
    fn images_split_paragraphs() {
        let s = stored();
        assert_eq!(blocks("![a](x.png)"), json!([img(&s, "a")]));
        assert_eq!(
            blocks("before ![a](x.png) after"),
            json!([
                p(json!([t("before")])),
                img(&s, "a"),
                p(json!([t("after")]))
            ])
        );
        assert_eq!(
            blocks("![a](x.png) after"),
            json!([img(&s, "a"), p(json!([t("after")]))])
        );
        assert_eq!(
            blocks("*before ![a *b*](x.png \"T\")*"),
            json!([
                p(json!([tm("before", json!([{"type": "italic"}]))])),
                {"type": "image", "attrs": {"src": s, "alt": "a b", "title": "T"}},
            ])
        );
        assert_eq!(
            blocks("![r](https://cdn.x.y/r.png)![m](missing.png)"),
            json!([img("https://cdn.x.y/r.png", "r"), missing("missing.png")])
        );
    }

    #[test]
    fn images_in_headings_and_links() {
        let s = stored();
        let c = conv("## Head ![a](x.png) end\n\n[go ![b](y.png) on](https://x.y/)");
        assert_eq!(
            c.doc["content"],
            json!([
                h(2, "Head end"),
                img(&s, "a"),
                p(json!([tm("go", json!([link("https://x.y/")]))])),
                img(&s, "b"),
                p(json!([tm("on", json!([link("https://x.y/")]))])),
            ])
        );
        let c = conv("# ![logo](x.png) Name\n\ntext");
        assert_eq!(c.title.as_deref(), Some("Name"));
        assert_eq!(
            c.doc["content"],
            json!([img(&s, "logo"), p(json!([t("text")]))])
        );
    }

    #[test]
    fn wikilink_images_and_links() {
        let mut seen = Vec::new();
        let mut resolve = |r: &ImageRef| {
            seen.push((r.src.to_string(), r.alt.to_string(), r.wikilink));
            test_resolve(r)
        };
        let c = convert(
            b"![[a b.png]] ![[c.png|Alt text]] ![[d.png|300]] [[Some note]] [[Note|shown]]",
            &mut resolve,
            &Options {
                missing_label: &label,
            },
        )
        .unwrap();
        assert_eq!(
            seen,
            [
                ("a b.png".to_string(), String::new(), true),
                ("c.png".to_string(), "Alt text".to_string(), true),
                ("d.png".to_string(), String::new(), true),
            ]
        );
        let s = stored();
        assert_eq!(
            c.doc["content"],
            json!([
                img(&s, ""),
                img(&s, "Alt text"),
                img(&s, ""),
                p(json!([t("Some note shown")]))
            ])
        );
        assert_eq!(c.links_dropped, ["Some note", "Note"]);
    }

    #[test]
    fn resolved_sources_are_checked() {
        assert_eq!(
            blocks("![x](bad:thing.png)"),
            json!([missing("bad:thing.png")])
        );
    }

    #[test]
    fn footnotes_are_numbered_and_listed_at_the_end() {
        let c = conv(
            "First[^b] then[^a] again[^b] and [^none].\n\n[^a]: Note *A*.\n[^b]: Note B.\n\n    more B\n[^c]: Unused.",
        );
        assert_eq!(
            c.doc["content"],
            json!([
                p(json!([t("First[1] then[2] again[1] and [^none].")])),
                {"type": "horizontalRule"},
                {"type": "orderedList", "attrs": {"start": 1}, "content": [
                    li(json!([p(json!([t("Note B.")])), p(json!([t("more B")]))])),
                    li(json!([p(json!([t("Note "), tm("A", json!([{"type": "italic"}])), t(".")]))])),
                    li(json!([p(json!([t("Unused.")]))])),
                ]},
            ])
        );
    }

    #[test]
    fn raw_html() {
        let s = stored();
        let c = conv(
            "a<br>b<br/>c<BR />d <span>e</span> <!-- c --> <img src=\"x.png\" alt='A &amp; B'> f\n\n\
             <img src=\"y.png\">\n\n<div>\n<b>gone</b>\n</div>\n\n<!-- block comment -->",
        );
        assert_eq!(
            c.doc["content"],
            json!([
                p(json!([
                    t("a"), {"type": "hardBreak"}, t("b"), {"type": "hardBreak"}, t("c"),
                    {"type": "hardBreak"}, t("d e"),
                ])),
                img(&s, "A & B"),
                p(json!([t("f")])),
                img(&s, ""),
            ])
        );
        assert_eq!(c.raw_html_removed, 5);
    }

    #[test]
    fn adjacent_texts_merge() {
        assert_eq!(blocks("a&amp;b [c]"), json!([p(json!([t("a&b [c]")]))]));
    }

    fn depth_of(v: &Value, kind: &str) -> usize {
        let own = usize::from(v["type"] == kind);
        own + v["content"]
            .as_array()
            .map(|c| c.iter().map(|n| depth_of(n, kind)).max().unwrap_or(0))
            .unwrap_or(0)
    }

    #[test]
    fn deep_nesting_is_flattened() {
        let md = format!("{} deep\n\n{}", ">".repeat(30), "> ".repeat(3));
        let c = conv(&md);
        assert_eq!(depth_of(&c.doc, "blockquote"), MAX_BLOCK_DEPTH);
        assert!(c.doc.to_string().contains("deep"));
        let mut md = String::new();
        for i in 0..30 {
            md.push_str(&format!("{}- item {i}\n", "  ".repeat(i)));
        }
        let c = conv(&md);
        assert_eq!(depth_of(&c.doc, "bulletList") * 2, MAX_BLOCK_DEPTH);
        let text = c.doc.to_string();
        for i in 0..30 {
            assert!(text.contains(&format!("item {i}\"")), "{i}");
        }
        let html = crate::render::doc::render(&text).unwrap();
        assert!(html.html.contains("item 29"));
        // A table that does not fit becomes paragraphs.
        let md = format!(
            "{}| a | b |\n{}|---|---|\n{}| c | d |",
            "> ".repeat(18),
            "> ".repeat(18),
            "> ".repeat(18)
        );
        let c = conv(&md);
        assert!(!c.doc.to_string().contains("table"));
        assert!(c.doc.to_string().contains(r#""text":"d""#));
    }

    #[test]
    fn size_limits() {
        assert_eq!(
            conv_bytes(&vec![b'a'; MD_FILE_MAX + 1]),
            Err(MarkdownError::TooLarge)
        );
        assert!(conv_bytes(&vec![b'a'; MD_FILE_MAX]).is_ok());
        let mut table = String::from("|a|\n|-|\n");
        while table.len() < MD_FILE_MAX - 4 {
            table.push_str("|b|\n");
        }
        assert_eq!(conv_bytes(table.as_bytes()), Err(MarkdownError::TooLong));
        // Many runs inside one link with a long URL: each run repeats the
        // href in the JSON, so this is too long, and found out quickly
        // (the href is shared, not compared or copied per run).
        let md = format!(
            "[{}](https://x.y/{})",
            "*a* ".repeat(40_000),
            "b".repeat(300_000)
        );
        let started = std::time::Instant::now();
        assert_eq!(conv_bytes(md.as_bytes()), Err(MarkdownError::TooLong));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        // Many footnote definitions: duplicates and ordering are looked up,
        // not scanned.
        let mut md = String::new();
        let mut n = 0;
        while md.len() < MD_FILE_MAX - 20 {
            md.push_str(&format!("[^{n}]:x\n"));
            n += 1;
        }
        let started = std::time::Instant::now();
        assert_eq!(conv_bytes(md.as_bytes()), Err(MarkdownError::TooLong));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // One paragraph of short formatted runs: refused while the runs are
        // buffered, long before the end of the paragraph.
        let md = "*a* ".repeat(MD_FILE_MAX / 4);
        let mut resolve = test_resolve;
        let opts = Options {
            missing_label: &label,
        };
        let mut b = Builder::new(&mut resolve, &opts, HashSet::new(), false, false);
        let mut events = 0;
        for event in Parser::new_ext(&md, parse_options()) {
            b.event(event);
            events += 1;
            if b.size + b.pending > doc::MAX_JSON_BYTES {
                break;
            }
        }
        assert!(b.size + b.pending > doc::MAX_JSON_BYTES);
        assert!(events < 400_000, "{events} events");
        assert_eq!(conv_bytes(md.as_bytes()), Err(MarkdownError::TooLong));
        let md: String = (0..5_000).map(|i| format!("[^{i}]:x\n")).collect();
        let c = conv(&md);
        let list = c.doc["content"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(list["content"].as_array().unwrap().len(), 5_000);
        assert_eq!(list["content"][4_999]["content"][0], p(json!([t("x")])));
    }

    #[test]
    fn invalid_utf8_bom_and_nfc() {
        let c = conv_bytes(b"\xef\xbb\xbfa\xffb").unwrap();
        assert!(c.invalid_utf8);
        assert_eq!(c.doc["content"], json!([p(json!([t("a\u{fffd}b")]))]));
        let c = conv("Vie\u{0302}\u{0323}t");
        assert!(!c.invalid_utf8);
        assert_eq!(c.doc["content"], json!([p(json!([t("Việt")]))]));
    }

    #[test]
    fn output_renders() {
        let c = conv("# T\n\n## A\n\ntext [l](https://x.y) ![i](x.png)\n\n> [!TIP]\n> t");
        let html = crate::render::doc::render(&c.doc.to_string()).unwrap().html;
        assert!(html.contains(r#"<h2 id="h-a">A</h2>"#), "{html}");
        assert!(
            html.contains(&format!(r#"<img src="{}""#, stored())),
            "{html}"
        );
        assert!(html.contains("callout-tip"), "{html}");
    }
}
