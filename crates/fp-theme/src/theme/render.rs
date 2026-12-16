//! A loaded theme and its render: the [`Theme`] value, its hashed assets,
//! and the limits every render runs under (fuel and output size).

use std::sync::Arc;

use bytes::Bytes;
use minijinja::{Environment, Error, ErrorKind, Value};
use sha2::{Digest, Sha256};

use super::load::{BUILTIN_NAME, ThemeSource};
use super::options::{self, OptionDecl};
use super::strings::Catalogs;

/// Template instructions allowed per render, so a runaway loop in a theme
/// cannot hold a worker. Fuel counts instructions, not the work each one
/// does (`"a" * 1000000` is one): [`MAX_OUTPUT`] caps the page, and the
/// server runs uploaded themes off its async workers with a time limit.
pub(super) const FUEL_PER_RENDER: u64 = 2_000_000;

/// The largest page a template may produce, in bytes. Real pages are tens
/// of KiB; the cap stops a theme from answering with hundreds of MiB.
pub const MAX_OUTPUT: usize = 4 * 1024 * 1024;

/// A writer that refuses to grow past [`MAX_OUTPUT`].
struct Capped(Vec<u8>);

impl std::io::Write for Capped {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + buf.len() > MAX_OUTPUT {
            return Err(std::io::Error::other(format!(
                "the page is larger than {MAX_OUTPUT} bytes"
            )));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Render `template` into at most [`MAX_OUTPUT`] bytes.
pub(super) fn render_capped(
    template: &minijinja::Template<'_, '_>,
    ctx: Value,
) -> Result<String, Error> {
    let mut out = Capped(Vec::new());
    template.render_captured_to(ctx, &mut out)?;
    // Templates only write `str`s, so the bytes are UTF-8.
    String::from_utf8(out.0)
        .map_err(|_| Error::new(ErrorKind::WriteFailure, "the page is not UTF-8"))
}

/// A static file of the theme, served at `/assets/{theme}/{hash8}/{path}`.
pub struct ThemeAsset {
    /// Path below `assets/`, e.g. `style.css` or `fonts/x.woff2`.
    pub path: String,
    pub content_type: &'static str,
    /// Cheap to clone: embedded files are borrowed, stylesheets shared.
    pub bytes: Bytes,
    /// First 8 hex characters of the SHA-256 of `bytes`.
    pub hash8: String,
}

/// Rendering a theme template failed.
#[derive(Debug, thiserror::Error)]
pub enum ThemeError {
    #[error("theme template failed: {0}")]
    Render(#[from] Error),
}

/// A loaded theme, ready to render.
pub struct Theme {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) source: ThemeSource,
    pub(super) env: Environment<'static>,
    pub(super) assets: Vec<ThemeAsset>,
    pub(super) options: Vec<OptionDecl>,
    /// The string catalogs `t()` reads, kept for [`Theme::missing_strings`].
    pub(super) catalogs: Arc<Catalogs>,
}

impl std::fmt::Debug for Theme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Theme")
            .field("name", &self.name)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl Theme {
    /// The theme's name (its URL segment under `/assets/`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The theme's `MAJOR.MINOR.PATCH` version.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Where the theme was loaded from.
    pub fn source(&self) -> ThemeSource {
        self.source
    }

    /// The key naming this installed theme: [`BUILTIN_NAME`] for the
    /// built-in theme, `name@version` for an uploaded one.
    pub fn key(&self) -> String {
        match self.source {
            ThemeSource::Builtin => BUILTIN_NAME.to_string(),
            ThemeSource::Uploaded => format!("{}@{}", self.name, self.version),
        }
    }

    /// Whether the theme ships `assets/screenshot.png`.
    pub fn has_screenshot(&self) -> bool {
        self.screenshot().is_some()
    }

    /// The theme's `assets/screenshot.png`, if it ships one.
    pub fn screenshot(&self) -> Option<&ThemeAsset> {
        self.assets.iter().find(|a| a.path == "screenshot.png")
    }

    /// The options the theme declares, in manifest order.
    pub fn options(&self) -> &[OptionDecl] {
        &self.options
    }

    /// The `options` template variable: every declared option's saved
    /// value when it is still valid, else its default. Saved keys the theme
    /// no longer declares are dropped.
    pub fn resolve_options(&self, saved: &serde_json::Value) -> serde_json::Value {
        options::resolve(&self.options, saved)
    }

    /// Check the admin options form (field name = option key; an unchecked
    /// checkbox, which sends nothing, is `false`) into values to save. The
    /// error names the option and a stable code (`theme_option_color`,
    /// `theme_option_choice` or `theme_option_text`).
    pub fn validate_options(
        &self,
        form: &[(String, String)],
    ) -> Result<serde_json::Value, (String, &'static str)> {
        options::validate(&self.options, form)
    }

    /// Whether the theme has the template `name`, for the optional ones
    /// (`about.html`).
    pub fn has_template(&self, name: &str) -> bool {
        self.env.get_template(name).is_ok()
    }

    /// Render a contract template with `ctx` (which must hold `site`). A
    /// page larger than [`MAX_OUTPUT`] is an error, not a huge string.
    pub fn render(&self, template: &str, ctx: Value) -> Result<String, ThemeError> {
        Ok(render_capped(&self.env.get_template(template)?, ctx)?)
    }

    /// The `(language, key)` pairs `t()` has not found in this theme's
    /// catalogs so far, sorted by language, then key.
    pub fn missing_strings(&self) -> Vec<(&'static str, String)> {
        let mut missing: Vec<(&'static str, String)> = self
            .catalogs
            .missing
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect();
        missing.sort();
        missing
    }

    /// The asset at `path`, only when `hash8` is its current hash.
    pub fn asset(&self, hash8: &str, path: &str) -> Option<&ThemeAsset> {
        self.assets
            .iter()
            .find(|a| a.path == path && a.hash8 == hash8)
    }
}

impl ThemeAsset {
    pub(super) fn new(path: String, content_type: &'static str, bytes: Bytes) -> Self {
        let digest = Sha256::digest(&bytes);
        let hash8 = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
        Self {
            path,
            content_type,
            bytes,
            hash8,
        }
    }
}
