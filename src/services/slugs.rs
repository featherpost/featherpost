//! URL slugs for posts and tags.

use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Longest slug, in bytes (slugs are ASCII).
pub const MAX_SLUG_LEN: usize = 80;

/// Turn a title or tag name into a slug: accents removed (`đ` → `d`),
/// lowercase ASCII letters and digits joined by single hyphens. Returns an
/// empty string when nothing usable is left.
pub fn slugify(input: &str) -> String {
    let mut slug = String::new();
    let mut pending_hyphen = false;
    for c in input.nfd().filter(|c| !is_combining_mark(*c)) {
        let c = match c {
            'đ' | 'Đ' => 'd',
            c => c.to_ascii_lowercase(),
        };
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if pending_hyphen && !slug.is_empty() {
                slug.push('-');
            }
            pending_hyphen = false;
            slug.push(c);
        } else {
            pending_hyphen = true;
        }
    }
    if slug.len() > MAX_SLUG_LEN {
        let cut = &slug[..=MAX_SLUG_LEN];
        let end = match cut.rfind('-') {
            Some(i) if i > 0 => i,
            _ => MAX_SLUG_LEN,
        };
        slug.truncate(end);
    }
    slug
}

/// A slug typed by the admin: `^[a-z0-9]+(-[a-z0-9]+)*$`, at most 80 bytes.
pub fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_SLUG_LEN
        && s.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_folds_vietnamese() {
        assert_eq!(slugify("Đường về nhà"), "duong-ve-nha");
        assert_eq!(
            slugify("Tiếng Việt có dấu: ỡ Ữ ặ"),
            "tieng-viet-co-dau-o-u-a"
        );
    }

    #[test]
    fn slugify_cases() {
        assert_eq!(slugify("  Hello, World!! "), "hello-world");
        assert_eq!(slugify("Rust 2024: async"), "rust-2024-async");
        assert_eq!(slugify("!!!"), "");
        assert_eq!(slugify("日本語"), "");
        let long = slugify(&"ab ".repeat(100));
        assert!(long.len() <= 80, "{long}");
        assert!(!long.ends_with('-'));
        assert!(valid_slug(&long));
        let one_word = slugify(&"a".repeat(200));
        assert_eq!(one_word.len(), 80);
    }

    #[test]
    fn valid_slug_rules() {
        assert!(valid_slug("a-b"));
        assert!(valid_slug("rust-2024"));
        assert!(!valid_slug("a--b"));
        assert!(!valid_slug("-a"));
        assert!(!valid_slug("a-"));
        assert!(!valid_slug("A"));
        assert!(!valid_slug(""));
        assert!(!valid_slug("đ"));
        assert!(!valid_slug(&"a".repeat(81)));
    }
}
