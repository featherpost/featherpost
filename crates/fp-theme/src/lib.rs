//! The Featherpost theme core: a theme's manifest and options, loading it
//! from a zip's entries or a folder, the checks of an admin upload (archive
//! limits, the no-JavaScript rule, the asset charset, template compile and
//! a render of every sample page) and the Content Security Policies theme
//! pages are served under.
//!
//! The Featherpost server and the theme kit (`fp-theme-kit`, binary
//! `fpost-theme`) both use it, so an
//! author's check and the admin's upload give the same verdict. The crate
//! has no HTTP, database or async runtime, and knows nothing of the admin's
//! message catalog: errors carry stable codes (`zip_not_zip`,
//! `theme_invalid`, …) that the server maps to its own keys.
//!
//! A theme folder is checked as the zip [`pack::pack_bytes`] makes of it
//! ([`folder::walk`], then [`check::check_zip`]); [`report`] formats the
//! verdict for `fpost theme check` and `fpost-theme check`.
//!
//! With the `builtin` feature, the built-in default theme is embedded
//! ([`Theme::load_builtin`]).

pub mod archive;
pub mod check;
pub mod color_scheme;
pub mod csp;
pub mod dates;
pub mod folder;
pub mod head;
pub mod pack;
pub mod report;
mod theme;

pub use color_scheme::ColorScheme;
pub use dates::SiteLanguage;
#[cfg(feature = "builtin")]
pub use theme::builtin_entries;
pub use theme::{
    BUILTIN_NAME, CHECK_FRAME_BASE, CONTRACT_TEMPLATES, CONTRACT_VERSION, MAX_TEXT_CHARS,
    OptionChoice, OptionDecl, OptionKind, OptionLabel, SAMPLE_COVER_640_URL, SAMPLE_COVER_URL,
    SamplePage, Theme, ThemeAsset, ThemeError, ThemeLoadError, ThemeSource, valid_name,
    valid_version,
};
