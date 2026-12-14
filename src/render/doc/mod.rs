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

mod document;
mod links;
#[cfg(test)]
mod tests;
mod writer;

pub use document::{DocError, Heading, MAX_DEPTH, MAX_JSON_BYTES, Rendered, empty_doc, render};
pub(crate) use links::{LinkKind, link_kind};
pub use writer::{FONTS, MARKS, NODES};
