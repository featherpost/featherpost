//! The built-in default theme's files, embedded at compile time (only with
//! the `builtin` feature, and in tests).

use bytes::Bytes;

/// A theme file: its path inside the theme directory and its bytes.
type ThemeFile = (&'static str, &'static [u8]);

/// A file of the built-in theme, which stays in the server's
/// `themes/default/` (two levels above this crate).
macro_rules! theme_file {
    ($path:literal) => {
        (
            $path,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../themes/default/",
                $path
            )) as &[u8],
        )
    };
}

/// The built-in default theme, embedded at compile time (only with the
/// `builtin` feature).
pub(super) static BUILTIN: &[ThemeFile] = &[
    theme_file!("theme.toml"),
    theme_file!("locales/en.toml"),
    theme_file!("locales/vi.toml"),
    theme_file!("templates/base.html"),
    theme_file!("templates/_post_item.html"),
    theme_file!("templates/_paging.html"),
    theme_file!("templates/index.html"),
    theme_file!("templates/post.html"),
    theme_file!("templates/about.html"),
    theme_file!("templates/tag.html"),
    theme_file!("templates/tags.html"),
    theme_file!("templates/search.html"),
    theme_file!("templates/404.html"),
    theme_file!("assets/style.css"),
    theme_file!("assets/logo.svg"),
    theme_file!("assets/screenshot.png"),
    theme_file!("README.md"),
    theme_file!("LICENSE"),
];

/// The built-in theme's files, borrowed from the binary (no copy): what
/// the admin zips when someone downloads it.
pub fn builtin_entries() -> Vec<(String, Bytes)> {
    BUILTIN
        .iter()
        .map(|&(path, bytes)| (path.to_string(), Bytes::from_static(bytes)))
        .collect()
}
