//! The entry point: decoding, front matter, the title, and the pre-pass
//! that tells the builder what it must know before it starts.

use std::collections::HashSet;

use pulldown_cmark::{Event, HeadingLevel, Options as ParseOptions, Parser, Tag, TagEnd};
use serde_json::Value;
use unicode_normalization::{UnicodeNormalization, is_nfc};

use super::MD_FILE_MAX;
use super::builder::Builder;
use super::images::img_tag;
use crate::render::doc;
use crate::render::front_matter::{self, FrontMatter};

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
    /// An h1 that is the first block is the title also when more h1s
    /// follow (a CV with one h1 a section); else only the file's single h1.
    pub leading_h1_is_title: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Converted {
    /// TipTap JSON, root `{"type":"doc"}`.
    pub doc: Value,
    /// The front matter title, else the leading h1 (removed from the
    /// body; see [`Options::leading_h1_is_title`]); not cut to length.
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

pub(super) fn parse_options() -> ParseOptions {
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
    let h1_title = (scan.first_is_h1 && (scan.h1s == 1 || opts.leading_h1_is_title))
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
