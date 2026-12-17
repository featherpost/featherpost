//! Public themes: manifest, templates, string catalogs and hashed assets
//! (theme contract v1, docs/themes.md). The built-in default theme is
//! embedded in the binary; uploaded themes load from a directory. Loading
//! and its checks live in `load`, the sample render of every template in
//! `samples`.
//!
//! Site settings change at runtime, so nothing about the site lives in the
//! template environment: every render gets a `site` value, and `t()`,
//! `date` and `iso` read the language and time zone from it.
//!
//! The [`Theme`] value and its render limits are in `render`, the string
//! catalogs and `t()` in `strings`, the `date` and `iso` filters in
//! `filters`, the embedded built-in theme in `builtin`. Loading is in
//! `load`, with its error in `error`, the manifest in `manifest`, the
//! allowed files in `layout` and the hashed assets in `assets`.

mod assets;
#[cfg(any(test, feature = "builtin"))]
mod builtin;
mod error;
mod filters;
mod layout;
mod load;
mod manifest;
mod options;
mod render;
mod sample_data;
mod samples;
mod strings;
#[cfg(test)]
mod tests;

#[cfg(feature = "builtin")]
pub use builtin::builtin_entries;
pub use error::ThemeLoadError;
pub use load::{BUILTIN_NAME, ThemeSource};
pub(crate) use manifest::manifest_summary;
pub use manifest::{valid_name, valid_version};
pub use options::{MAX_TEXT_CHARS, OptionChoice, OptionDecl, OptionKind, OptionLabel};
pub use render::{Theme, ThemeAsset, ThemeError};
pub use samples::{CHECK_FRAME_BASE, SAMPLE_COVER_640_URL, SAMPLE_COVER_URL, SamplePage};

/// The theme contract version this build understands.
pub const CONTRACT_VERSION: &str = "1";

/// Templates every theme must provide. `about.html` is optional and not
/// listed: see [`Theme::has_template`].
pub const CONTRACT_TEMPLATES: &[&str] = &[
    "base.html",
    "index.html",
    "post.html",
    "tag.html",
    "tags.html",
    "search.html",
    "404.html",
];
