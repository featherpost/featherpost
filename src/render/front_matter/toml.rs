//! TOML front matter, read with the `toml` crate.

use super::Entry;

/// Deepest `[`/`{` nesting given to the TOML parser.
const TOML_MAX_NESTING: usize = 32;

pub(super) fn parse_toml(src: &str, malformed: &mut bool) -> Vec<(String, Entry)> {
    // The parser recurses on nested arrays and inline tables; refuse deep
    // nesting before it sees it (string contents count too: harmless).
    let (mut depth, mut max) = (0usize, 0usize);
    for b in src.bytes() {
        match b {
            b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let table = match (max <= TOML_MAX_NESTING)
        .then(|| ::toml::from_str::<::toml::Table>(src).ok())
        .flatten()
    {
        Some(t) => t,
        None => {
            *malformed = true;
            return Vec::new();
        }
    };
    table
        .into_iter()
        .map(|(key, value)| {
            let entry = match value {
                ::toml::Value::Array(items) => items
                    .into_iter()
                    .map(toml_scalar)
                    .collect::<Option<Vec<_>>>()
                    .map_or(Entry::Skipped, Entry::List),
                other => toml_scalar(other).map_or(Entry::Skipped, Entry::Str),
            };
            (key, entry)
        })
        .collect()
}

fn toml_scalar(value: ::toml::Value) -> Option<String> {
    Some(match value {
        ::toml::Value::String(s) => s,
        ::toml::Value::Integer(n) => n.to_string(),
        ::toml::Value::Float(f) => f.to_string(),
        ::toml::Value::Boolean(b) => b.to_string(),
        ::toml::Value::Datetime(d) => d.to_string(),
        ::toml::Value::Array(_) | ::toml::Value::Table(_) => return None,
    })
}
