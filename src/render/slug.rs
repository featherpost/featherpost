//! Slugs from free text (pure; shared by services and the document renderer).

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
