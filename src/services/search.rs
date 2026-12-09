//! Full-text search input: folding, safe FTS5 queries and highlighting.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Most terms used from one query.
const MAX_TERMS: usize = 8;

/// Map `đ`/`Đ` to `d`/`D`. FTS5's `remove_diacritics` does not fold them,
/// so indexed text and queries both go through this.
pub fn fold_d(s: &str) -> String {
    s.replace('đ', "d").replace('Đ', "D")
}

/// Build an FTS5 query from what a reader typed: every term quoted (so
/// operators and column filters are plain text), terms ANDed, the last one
/// matched as a prefix. `None` when nothing searchable is left.
pub fn fts_query(input: &str) -> Option<String> {
    let folded = fold_d(input);
    let terms: Vec<String> = folded
        // Control characters (NUL ends an FTS5 string) separate terms too.
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .take(MAX_TERMS)
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect();
    if terms.is_empty() {
        return None;
    }
    Some(terms.join(" ") + "*")
}

/// One piece of a highlighted text: `marked` pieces match a search term.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub marked: bool,
}

/// A character as search compares it: lowercase, no accents, `đ` as `d`.
fn fold_char(c: char) -> String {
    c.to_lowercase()
        .flat_map(|l| l.nfd())
        .filter(|ch| !is_combining_mark(*ch))
        .map(|ch| if ch == 'đ' { 'd' } else { ch })
        .collect()
}

fn fold(s: &str) -> String {
    s.chars().map(fold_char).collect()
}

/// The words of a query as the index sees them: folded, split on anything
/// that is not a letter or digit.
fn query_words(query: &str) -> Vec<String> {
    query
        .split(|c: char| c.is_whitespace() || c.is_control())
        .take(MAX_TERMS)
        .flat_map(|term| {
            fold(term)
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Split `text` into pieces, marking the words that match `query` the way
/// the search does: ignoring case and accents, whole words, the last query
/// word also as a prefix. Text with no match is one unmarked piece.
pub fn highlight(text: &str, query: &str) -> Vec<Piece> {
    let words = query_words(query);
    let chars: Vec<char> = text.chars().collect();
    let folded: Vec<String> = chars.iter().map(|c| fold_char(*c)).collect();
    let mut marked = vec![false; chars.len()];
    // Word boundaries in the original text.
    let mut start = 0;
    while start < chars.len() {
        if !chars[start].is_alphanumeric() {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < chars.len() && chars[end].is_alphanumeric() {
            end += 1;
        }
        let word: String = folded[start..end].concat();
        for (i, q) in words.iter().enumerate() {
            let last = i + 1 == words.len();
            if word == *q {
                marked[start..end].fill(true);
            } else if last && word.starts_with(q.as_str()) {
                // Mark the characters that make up the prefix.
                let mut len = 0;
                let mut n = 0;
                while n < end - start && len < q.len() {
                    len += folded[start + n].len();
                    n += 1;
                }
                marked[start..start + n].fill(true);
            }
        }
        start = end;
    }
    let mut pieces: Vec<Piece> = Vec::new();
    for (c, m) in chars.into_iter().zip(marked) {
        match pieces.last_mut() {
            Some(p) if p.marked == m => p.text.push(c),
            _ => pieces.push(Piece {
                text: c.to_string(),
                marked: m,
            }),
        }
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(text: &str, query: &str) -> Vec<String> {
        highlight(text, query)
            .into_iter()
            .filter(|p| p.marked)
            .map(|p| p.text)
            .collect()
    }

    #[test]
    fn highlight_ignores_case_and_accents() {
        assert_eq!(marks("Ghi chép Rust: lỗi", "rust"), ["Rust"]);
        assert_eq!(marks("Sao lưu dữ liệu", "sao luu"), ["Sao", "lưu"]);
        assert_eq!(marks("Đường về nhà", "duong"), ["Đường"]);
    }

    #[test]
    fn highlight_matches_whole_words_and_a_last_prefix() {
        // "rust" is not a prefix query here: "trust" and "rusty" stay plain.
        assert_eq!(marks("trust rusty rust", "rust blog"), ["rust"]);
        assert_eq!(marks("Rustacean", "rust"), ["Rust"]);
        assert_eq!(marks("dữ liệu", "du li"), ["dữ", "li"]);
    }

    #[test]
    fn highlight_keeps_the_text_whole() {
        let text = "a <b> & \"c\"";
        let pieces = highlight(text, "b c");
        assert_eq!(
            pieces.iter().map(|p| p.text.as_str()).collect::<String>(),
            text
        );
        assert_eq!(
            highlight("plain", "zzz"),
            [Piece {
                text: "plain".into(),
                marked: false
            }]
        );
        assert!(highlight("", "x").is_empty());
        assert_eq!(marks("c++ and c", "c++"), ["c", "c"]);
    }

    #[test]
    fn fold_d_only_changes_d() {
        assert_eq!(fold_d("Đường đi ĐÂU"), "Dường di DÂU");
    }

    #[test]
    fn fts_query_quotes_every_term() {
        assert_eq!(fts_query("c++ rust").as_deref(), Some(r#""c++" "rust"*"#));
        assert_eq!(fts_query(r#"say "hi"#).as_deref(), Some(r#""say" """hi"*"#));
        assert_eq!(
            fts_query("NEAR title:x").as_deref(),
            Some(r#""NEAR" "title:x"*"#)
        );
        assert_eq!(fts_query(" - * "), None);
        assert_eq!(fts_query(""), None);
        assert_eq!(fts_query("Đường").as_deref(), Some(r#""Dường"*"#));
        assert_eq!(fts_query("a\u{0}b").as_deref(), Some(r#""a" "b"*"#));
        assert_eq!(fts_query("\u{0}\u{1f}"), None);
    }

    #[test]
    fn fts_query_keeps_at_most_eight_terms() {
        let q = fts_query("a b c d e f g h i j").unwrap();
        assert_eq!(q.matches('"').count(), 16);
        assert!(q.ends_with(r#""h"*"#));
    }
}
