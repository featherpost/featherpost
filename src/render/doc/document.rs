//! The entry point: the input limits, the rendered document and what it
//! says about itself.

use serde_json::Value;

use super::writer::Writer;

/// A rendered document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub html: String,
    /// Plain text for search and summaries: one line per block.
    pub text: String,
    /// Font names used, without duplicates, in order of first use.
    pub fonts: Vec<String>,
    /// h2 and h3 headings in document order.
    pub outline: Vec<Heading>,
    /// Whitespace-separated words in `text`.
    pub word_count: u32,
}

/// An h2 or h3 heading with the `id` it carries in the HTML.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Heading {
    pub level: u8,
    pub id: String,
    pub text: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DocError {
    #[error("document too large")]
    TooLarge,
    #[error("document nested too deeply")]
    TooDeep,
    #[error("not a valid document")]
    Invalid,
}

pub const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;
/// Deepest bracket nesting accepted in the JSON (objects and arrays).
/// Kept under serde_json's own limit of 128 so depth errors are ours.
pub const MAX_DEPTH: usize = 100;

/// The document a new post starts with.
pub fn empty_doc() -> &'static str {
    r#"{"type":"doc","content":[]}"#
}

/// Render TipTap JSON to HTML. Unknown nodes render their children only;
/// unknown marks and attributes that fail their check are dropped.
pub fn render(json: &str) -> Result<Rendered, DocError> {
    if json.len() > MAX_JSON_BYTES {
        return Err(DocError::TooLarge);
    }
    if nesting(json) > MAX_DEPTH {
        return Err(DocError::TooDeep);
    }
    let root: Value = serde_json::from_str(json).map_err(|_| DocError::Invalid)?;
    if root.get("type").and_then(Value::as_str) != Some("doc") {
        return Err(DocError::Invalid);
    }
    let mut out = Writer::default();
    out.children(&root);
    let text = out.text.trim().to_string();
    let word_count = u32::try_from(text.split_whitespace().count()).unwrap_or(u32::MAX);
    Ok(Rendered {
        html: crate::render::sanitize::clean(&out.html),
        text,
        fonts: out.fonts,
        outline: out.outline,
        word_count,
    })
}

/// Deepest nesting of `{`/`[` outside strings, without parsing.
fn nesting(json: &str) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for b in json.bytes() {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                max = max.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}
