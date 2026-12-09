//! Full-text search input: folding and safe FTS5 queries.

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

#[cfg(test)]
mod tests {
    use super::*;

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
