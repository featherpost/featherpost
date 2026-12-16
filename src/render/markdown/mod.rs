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
//! | heading | `heading`: a single h1 that is the first block becomes the title and is removed (unless the front matter has another title); then h1→2, h2→2, h3→3, h4–h6→4. With several h1, h1→2, h2→3, h3+→4, and none becomes the title, unless [`Options::leading_h1_is_title`]: then the h1 that is the first block does, as a single one would |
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

mod builder;
mod convert;
mod events;
mod images;
mod inline;
#[cfg(test)]
mod tests;

#[cfg(doc)]
use crate::render::doc;

pub use convert::{Converted, ImageRef, MarkdownError, Options, Resolved, convert};

/// Largest Markdown file converted. pulldown-cmark builds its whole event
/// tree first (about 48 bytes a node, in a doubling `Vec`): at 512 KiB of
/// dense inline markup that peaks near 72 MiB.
pub const MD_FILE_MAX: usize = 512 * 1024;
/// Deepest container nesting (quotes, callouts, lists and their items,
/// tables, rows and cells each count one).
pub const MAX_BLOCK_DEPTH: usize = 20;
