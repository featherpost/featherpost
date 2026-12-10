//! Every code `Theme::validate_options` can refuse with is, with the
//! `error.` prefix the server adds, a key of both admin catalogs. The theme library knows no admin strings, so the check lives
//! with the catalogs, in the server (moved from the library's options
//! tests).

mod common;

use bytes::Bytes;
use common::*;
use featherpost::render::i18n::{Locale, translate};
use fp_theme::{MAX_TEXT_CHARS, Theme, ThemeSource};

/// A theme with one option of every kind.
const OPTIONS: &str = r##"name = "paper"
version = "1.0.0"
featherpost = "1"
license = "MIT"

[[options]]
key = "accent"
type = "color"
default = "#AABBCC"
label = { en = "Accent colour", vi = "Màu nhấn" }

[[options]]
key = "layout"
type = "select"
default = "list"
label = { en = "Layout", vi = "Bố cục" }
choices = [
  { value = "list", label = { en = "List", vi = "Danh sách" } },
  { value = "grid", label = { en = "Grid", vi = "Lưới" } },
]

[[options]]
key = "show_toc"
type = "boolean"
default = true
label = { en = "Table of contents", vi = "Mục lục" }

[[options]]
key = "tagline"
type = "text"
default = "Hello"
label = { en = "Tagline", vi = "Khẩu hiệu" }
"##;

fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn every_option_error_key_is_in_the_admin_catalogs() {
    let files = with_file(builtin_files(), "theme.toml", OPTIONS)
        .into_iter()
        .map(|(path, bytes)| (path, Bytes::from(bytes)))
        .collect();
    let theme = Theme::from_entries(files, ThemeSource::Uploaded).unwrap();
    let good = [
        ("accent", "#000000"),
        ("layout", "list"),
        ("show_toc", "on"),
        ("tagline", "ok"),
    ];
    let long = "x".repeat(MAX_TEXT_CHARS + 1);
    let cases: &[(&str, Option<&str>)] = &[
        ("accent", Some("blue")),
        ("accent", None),
        ("layout", Some("masonry")),
        ("tagline", Some("a\nb")),
        ("tagline", Some(long.as_str())),
        ("tagline", None),
    ];
    for &(key, value) in cases {
        let mut pairs: Vec<(&str, &str)> =
            good.iter().copied().filter(|(k, _)| *k != key).collect();
        if let Some(value) = value {
            pairs.push((key, value));
        }
        let (field, code) = theme.validate_options(&form(&pairs)).unwrap_err();
        assert_eq!(field, key);
        assert!(!code.starts_with("error."), "{code}");
        let want = format!("error.{code}");
        assert!(
            translate(Locale::En, &want).is_some() && translate(Locale::Vi, &want).is_some(),
            "{want} missing from the admin catalogs"
        );
    }
}
