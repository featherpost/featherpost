//! The document builder: its state, node construction (counted towards the
//! size bound), the container stack and the final document.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use pulldown_cmark::{Alignment, LinkType};
use serde_json::{Map, Value, json};

use super::MAX_BLOCK_DEPTH;
use super::convert::{ImageRef, Options, Resolved};
use super::inline::{Inline, Link, Marks, text_len};

/// The block that is collecting inline content.
pub(super) enum Sink {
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
pub(super) enum Kind {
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

pub(super) struct Frame {
    pub(super) kind: Kind,
    /// Container depth at and including this frame.
    pub(super) depth: usize,
    /// The frame that receives blocks pushed while this one is on top.
    pub(super) target: usize,
    pub(super) content: Vec<Value>,
}

pub(super) struct ImageFrame {
    pub(super) link_type: LinkType,
    pub(super) dest: String,
    pub(super) title: String,
    pub(super) alt: String,
}

pub(super) struct Builder<'r, 'o> {
    pub(super) resolve: &'r mut dyn FnMut(&ImageRef) -> Resolved,
    pub(super) opts: &'o Options<'o>,
    pub(super) frames: Vec<Frame>,
    pub(super) sink: Option<Sink>,
    pub(super) bold: usize,
    pub(super) italic: usize,
    pub(super) strike: usize,
    pub(super) links: Vec<Option<Rc<Link>>>,
    pub(super) image: Option<ImageFrame>,
    pub(super) image_depth: usize,
    pub(super) html_block: Option<String>,
    pub(super) pending_task: Option<&'static str>,
    pub(super) shift: bool,
    pub(super) remove_h1: bool,
    pub(super) defined: HashSet<String>,
    pub(super) footnote_numbers: HashMap<String, usize>,
    pub(super) footnote_order: Vec<String>,
    /// Definition bodies by label, first definition wins.
    pub(super) footnote_defs: HashMap<String, Vec<Value>>,
    /// Labels in definition order.
    pub(super) footnote_defined_order: Vec<String>,
    /// An estimate of the JSON size of the nodes built so far (escapes
    /// not counted).
    pub(super) size: usize,
    /// The same estimate for the inline content buffered in `sink`, not
    /// yet built: counted as it arrives, so one long paragraph is refused
    /// before it is held whole.
    pub(super) pending: usize,
    pub(super) links_external: Unique,
    pub(super) links_dropped: Unique,
    /// The links last listed as external and as lost to a code span, to
    /// list each link once, not once per run.
    pub(super) last_external: Option<Rc<Link>>,
    pub(super) last_code: Option<Rc<Link>>,
    pub(super) raw_html_removed: u32,
}

impl<'r, 'o> Builder<'r, 'o> {
    pub(super) fn new(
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

    pub(super) fn node(&mut self, ty: &str, attrs: Option<Value>, content: Vec<Value>) -> Value {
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

    pub(super) fn text_node(&mut self, text: String, marks: &Marks) -> Value {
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

    pub(super) fn paragraph(&mut self, align: Option<&'static str>, content: Vec<Value>) -> Value {
        let attrs = align.map(|a| json!({"textAlign": a}));
        self.node("paragraph", attrs, content)
    }

    // ---- containers ----

    pub(super) fn top(&self) -> &Frame {
        self.frames.last().expect("the doc frame stays")
    }

    /// Open a container that needs `need` levels (itself and the children
    /// it must have), or flatten it when they do not fit.
    pub(super) fn open(&mut self, kind: Kind, need: usize) {
        let fits = self.top().depth + need <= MAX_BLOCK_DEPTH;
        self.open_child(fits, kind);
    }

    /// Open `kind` when `real`, else a skipped frame.
    pub(super) fn open_child(&mut self, real: bool, kind: Kind) {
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

    pub(super) fn push_block(&mut self, node: Value) {
        let target = self.top().target;
        self.frames[target].content.push(node);
    }

    pub(super) fn close(&mut self) {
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

    pub(super) fn finish(&mut self) -> Value {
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
pub(super) struct Unique {
    pub(super) list: Vec<String>,
    pub(super) seen: HashSet<String>,
}

impl Unique {
    pub(super) fn add(&mut self, item: &str) {
        if !item.is_empty() && !self.seen.contains(item) {
            self.seen.insert(item.to_string());
            self.list.push(item.to_string());
        }
    }
}
