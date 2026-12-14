//! Front matter at the very start of a Markdown file: YAML between `---`
//! lines or TOML between `+++` lines, at most [`FRONT_MATTER_MAX`] bytes.

mod block;
#[cfg(test)]
mod tests;
mod toml;
mod yaml;

pub use block::{Format, FrontMatter, Warning, split};

/// Largest front matter read, delimiters excluded. A longer block is cut
/// from the body but not read.
pub const FRONT_MATTER_MAX: usize = 16 * 1024;
/// Summaries are cut at a word boundary to this many characters.
pub const SUMMARY_MAX_CHARS: usize = 300;
/// At most this many tag names are kept.
pub const TAGS_MAX: usize = 20;

/// A front-matter value as far as the keys we read care.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Str(String),
    List(Vec<String>),
    /// No value (`key:`, `~`, `null`).
    Null,
    /// A construct this reader does not handle: named in `ignored`.
    Skipped,
}
