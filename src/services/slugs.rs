//! URL slugs for posts and tags.

pub use crate::render::slug::{MAX_SLUG_LEN, slugify};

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
