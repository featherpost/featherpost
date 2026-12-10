//! Public themes: manifest, templates, string catalogs and hashed assets
//! (theme contract v1, docs/themes.md). The built-in default theme is
//! embedded in the binary; uploaded themes load from a directory. Loading
//! and its checks live in `load`, the sample render of every template in
//! `samples`.
//!
//! Site settings change at runtime, so nothing about the site lives in the
//! template environment: every render gets a `site` value, and `t()`,
//! `date` and `iso` read the language and time zone from it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use minijinja::value::Kwargs;
use minijinja::{Environment, Error, ErrorKind, State, Value};
use sha2::{Digest, Sha256};

use crate::render::dates::{SiteLanguage, public_date};

mod load;
mod options;
mod samples;

pub use load::{BUILTIN_NAME, ThemeLoadError, ThemeSource, valid_name, valid_version};
pub use options::{MAX_TEXT_CHARS, OptionChoice, OptionDecl, OptionKind, OptionLabel};
pub use samples::{CHECK_FRAME_BASE, SamplePage};

/// The theme contract version this build understands.
pub const CONTRACT_VERSION: &str = "1";

/// Templates every theme must provide.
pub const CONTRACT_TEMPLATES: &[&str] = &[
    "base.html",
    "index.html",
    "post.html",
    "tag.html",
    "tags.html",
    "search.html",
    "404.html",
];

/// Template instructions allowed per render, so a runaway loop in a theme
/// cannot hold a worker.
const FUEL_PER_RENDER: u64 = 2_000_000;

/// A theme file: its path inside the theme directory and its bytes.
type ThemeFile = (&'static str, &'static [u8]);

macro_rules! theme_file {
    ($path:literal) => {
        (
            $path,
            include_bytes!(concat!("../../../themes/default/", $path)) as &[u8],
        )
    };
}

/// The built-in default theme, embedded at compile time.
static BUILTIN: &[ThemeFile] = &[
    theme_file!("theme.toml"),
    theme_file!("locales/en.toml"),
    theme_file!("locales/vi.toml"),
    theme_file!("templates/base.html"),
    theme_file!("templates/_post_item.html"),
    theme_file!("templates/_paging.html"),
    theme_file!("templates/index.html"),
    theme_file!("templates/post.html"),
    theme_file!("templates/tag.html"),
    theme_file!("templates/tags.html"),
    theme_file!("templates/search.html"),
    theme_file!("templates/404.html"),
    theme_file!("assets/style.css"),
    theme_file!("assets/logo.svg"),
    theme_file!("assets/fonts/OFL-be-vietnam-pro.txt"),
    theme_file!("assets/fonts/OFL-literata.txt"),
    theme_file!("assets/fonts/OFL-inter.txt"),
    theme_file!("assets/fonts/OFL-source-serif-4.txt"),
    theme_file!("assets/fonts/be-vietnam-pro-latin-400-normal.woff2"),
    theme_file!("assets/fonts/be-vietnam-pro-latin-ext-400-normal.woff2"),
    theme_file!("assets/fonts/be-vietnam-pro-vietnamese-400-normal.woff2"),
    theme_file!("assets/fonts/be-vietnam-pro-latin-500-normal.woff2"),
    theme_file!("assets/fonts/be-vietnam-pro-latin-ext-500-normal.woff2"),
    theme_file!("assets/fonts/be-vietnam-pro-vietnamese-500-normal.woff2"),
    theme_file!("assets/fonts/be-vietnam-pro-latin-600-normal.woff2"),
    theme_file!("assets/fonts/be-vietnam-pro-latin-ext-600-normal.woff2"),
    theme_file!("assets/fonts/be-vietnam-pro-vietnamese-600-normal.woff2"),
    theme_file!("assets/fonts/inter-latin-400-italic.woff2"),
    theme_file!("assets/fonts/inter-latin-400-normal.woff2"),
    theme_file!("assets/fonts/inter-latin-700-normal.woff2"),
    theme_file!("assets/fonts/inter-latin-ext-400-italic.woff2"),
    theme_file!("assets/fonts/inter-latin-ext-400-normal.woff2"),
    theme_file!("assets/fonts/inter-latin-ext-700-normal.woff2"),
    theme_file!("assets/fonts/inter-vietnamese-400-italic.woff2"),
    theme_file!("assets/fonts/inter-vietnamese-400-normal.woff2"),
    theme_file!("assets/fonts/inter-vietnamese-700-normal.woff2"),
    theme_file!("assets/fonts/literata-latin-400-italic.woff2"),
    theme_file!("assets/fonts/literata-latin-400-normal.woff2"),
    theme_file!("assets/fonts/literata-latin-600-normal.woff2"),
    theme_file!("assets/fonts/literata-latin-700-normal.woff2"),
    theme_file!("assets/fonts/literata-latin-ext-400-italic.woff2"),
    theme_file!("assets/fonts/literata-latin-ext-400-normal.woff2"),
    theme_file!("assets/fonts/literata-latin-ext-600-normal.woff2"),
    theme_file!("assets/fonts/literata-latin-ext-700-normal.woff2"),
    theme_file!("assets/fonts/literata-vietnamese-400-italic.woff2"),
    theme_file!("assets/fonts/literata-vietnamese-400-normal.woff2"),
    theme_file!("assets/fonts/literata-vietnamese-600-normal.woff2"),
    theme_file!("assets/fonts/literata-vietnamese-700-normal.woff2"),
    theme_file!("assets/fonts/source-serif-4-latin-400-italic.woff2"),
    theme_file!("assets/fonts/source-serif-4-latin-400-normal.woff2"),
    theme_file!("assets/fonts/source-serif-4-latin-700-normal.woff2"),
    theme_file!("assets/fonts/source-serif-4-latin-ext-400-italic.woff2"),
    theme_file!("assets/fonts/source-serif-4-latin-ext-400-normal.woff2"),
    theme_file!("assets/fonts/source-serif-4-latin-ext-700-normal.woff2"),
    theme_file!("assets/fonts/source-serif-4-vietnamese-400-italic.woff2"),
    theme_file!("assets/fonts/source-serif-4-vietnamese-400-normal.woff2"),
    theme_file!("assets/fonts/source-serif-4-vietnamese-700-normal.woff2"),
];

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
    name: String,
    version: String,
    source: ThemeSource,
    env: Environment<'static>,
    assets: Vec<ThemeAsset>,
    options: Vec<OptionDecl>,
    /// The string catalogs `t()` reads, kept for [`Theme::missing_strings`].
    catalogs: Arc<Catalogs>,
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
    /// error names the option and an admin catalog key.
    pub fn validate_options(
        &self,
        form: &[(String, String)],
    ) -> Result<serde_json::Value, (String, &'static str)> {
        options::validate(&self.options, form)
    }

    /// Render a contract template with `ctx` (which must hold `site`).
    pub fn render(&self, template: &str, ctx: Value) -> Result<String, ThemeError> {
        Ok(self.env.get_template(template)?.render(ctx)?)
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
    fn new(path: String, content_type: &'static str, bytes: Bytes) -> Self {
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

/// The theme's strings in both site languages.
struct Catalogs {
    en: HashMap<String, String>,
    vi: HashMap<String, String>,
    /// Missing keys already logged, so each is logged once.
    missing: Mutex<HashSet<(&'static str, String)>>,
}

impl Catalogs {
    fn parse(en: &str, vi: &str) -> Result<Self, ThemeLoadError> {
        let catalog = |path: &str, src: &str| {
            toml::from_str::<HashMap<String, String>>(src)
                .map_err(|e| ThemeLoadError::toml(path, src, &e))
        };
        let en = catalog("locales/en.toml", en)?;
        let vi = catalog("locales/vi.toml", vi)?;
        let en_keys: BTreeSet<&String> = en.keys().collect();
        let vi_keys: BTreeSet<&String> = vi.keys().collect();
        if en_keys != vi_keys {
            let diff: Vec<&&String> = en_keys.symmetric_difference(&vi_keys).collect();
            return Err(ThemeLoadError::at(
                "locales/vi.toml",
                format!("keys differ from locales/en.toml: {diff:?}"),
            ));
        }
        Ok(Self {
            en,
            vi,
            missing: Mutex::new(HashSet::new()),
        })
    }

    /// `true` the first time this `(language, key)` is reported missing.
    fn first_missing(&self, language: &'static str, key: &str) -> bool {
        self.missing
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert((language, key.to_string()))
    }

    /// `t(key, name=value, ...)`: the string for `key` in the site language
    /// with `{name}` replaced; a missing key renders as the key itself.
    fn t(&self, state: &State, key: &str, args: Kwargs) -> Result<String, Error> {
        let lang = site_language(state)?;
        let catalog = match lang {
            SiteLanguage::En => &self.en,
            SiteLanguage::Vi => &self.vi,
        };
        let Some(text) = catalog.get(key) else {
            if self.first_missing(lang.code(), key) {
                tracing::warn!(key, language = lang.code(), "missing theme string");
            }
            return Ok(key.to_string());
        };
        let text = fill(text, |name| {
            if args.has(name) {
                Ok(Some(args.get::<Value>(name)?.to_string()))
            } else {
                Ok(None)
            }
        })
        .map_err(|err| err.with_source(KeyContext(key.to_string())))?;
        // A value no placeholder asked for is a typo in the template.
        args.assert_all_used()
            .map_err(|err| err.with_source(KeyContext(key.to_string())))?;
        Ok(text)
    }
}

/// Names the catalog key in a `t()` error.
#[derive(Debug)]
struct KeyContext(String);

impl std::fmt::Display for KeyContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "in theme string {:?}", self.0)
    }
}

impl std::error::Error for KeyContext {}

/// Replace every `{name}` (lowercase letters, digits, `_`) in `text` with
/// `value(name)`, in one pass: a value is never searched for placeholders
/// itself. A placeholder without a value is an error. Braces around
/// anything else are kept as written.
fn fill(
    text: &str,
    value: impl Fn(&str) -> Result<Option<String>, Error>,
) -> Result<String, Error> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name = after.find('}').map(|close| &after[..close]).filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        });
        match name {
            Some(name) => {
                let filled = value(name)?.ok_or_else(|| {
                    Error::new(
                        ErrorKind::MissingArgument,
                        format!("no value for placeholder {{{name}}}"),
                    )
                })?;
                out.push_str(&filled);
                rest = &after[name.len() + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// `site.<field>` of the render context as a string.
fn site_field(state: &State, field: &str) -> Result<String, Error> {
    state
        .lookup("site")
        .and_then(|site| site.get_attr(field).ok())
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("the render context needs site.{field}"),
            )
        })
}

fn site_language(state: &State) -> Result<SiteLanguage, Error> {
    let code = site_field(state, "language")?;
    SiteLanguage::from_code(&code).ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("unknown site language {code:?}"),
        )
    })
}

/// `ts|date`: a stored UTC timestamp as a date in the site zone and language.
/// Unparseable input is returned unchanged and logged once per render.
fn date_filter(state: &mut State, ts: &str) -> Result<String, Error> {
    let lang = site_language(state)?;
    let zone = site_field(state, "timezone_name")?;
    let tz = TimeZone::get(&zone).map_err(|_| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("unknown time zone {zone:?}"),
        )
    })?;
    if ts.parse::<Timestamp>().is_err() {
        warn_bad_timestamp(state, ts);
    }
    Ok(public_date(ts, &tz, lang))
}

/// `ts|iso`: RFC 3339 in UTC, for `<time datetime>`. Unparseable input is
/// returned unchanged and logged once per render, like `date`: one bad
/// stored timestamp must not turn every page that lists the post into an
/// error.
fn iso_filter(state: &mut State, ts: &str) -> String {
    match ts.parse::<Timestamp>() {
        Ok(stamp) => stamp.to_string(),
        Err(_) => {
            warn_bad_timestamp(state, ts);
            ts.to_string()
        }
    }
}

/// Log an unparseable timestamp the first time a render meets one.
fn warn_bad_timestamp(state: &mut State, ts: &str) {
    if state.get_temp("bad_timestamp_logged").is_none() {
        state.set_temp("bad_timestamp_logged", Value::from(true));
        tracing::warn!(value = ts, "unparseable timestamp passed through unchanged");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use minijinja::context;

    fn site(language: &str) -> Value {
        context! {
            title => "Blog",
            description => "",
            language => language,
            timezone_name => "Asia/Ho_Chi_Minh",
            base_url => "https://blog.example.com",
            logo => Value::from(()),
            icon => Value::from(()),
        }
    }

    fn render_str(src: &str, language: &str) -> Result<String, Error> {
        let theme = Theme::load_builtin().unwrap();
        // Named `.html` so auto-escaping applies as in real templates.
        theme
            .env
            .render_named_str("test.html", src, context! { site => site(language) })
    }

    fn base(language: &str) -> Value {
        context! {
            site => site(language),
            nav => context! { home => "/", posts => "/posts", tags => "/tags", search => "/search", feed => "/feed.xml" },
            section => "home",
            canonical => "https://blog.example.com/",
            theme_name => "default",
            year => 2026,
            options => context! { accent => "#15171c", show_toc => true },
        }
    }

    fn item() -> Value {
        context! {
            title => "<b>Hi</b>",
            summary => "Sum",
            url => "/posts/hi",
            published_at => "2026-12-01T23:30:00Z",
            reading_minutes => 3,
            tags => vec![context! { name => "Hà Nội", slug => "ha-noi", url => "/tags/ha-noi" }],
            kind => "text",
            html => (),
        }
    }

    fn page() -> Value {
        context! { number => 1, total_pages => 2, newer_url => (), older_url => "/page/2" }
    }

    #[test]
    fn builtin_theme_loads_and_has_every_template() {
        let theme = Theme::load_builtin().unwrap();
        assert_eq!(theme.name(), "default");
        assert_eq!(theme.version, "1.0.0");
        for name in CONTRACT_TEMPLATES {
            assert!(theme.env.get_template(name).is_ok(), "{name}");
        }
        let css = theme.assets.iter().find(|a| a.path == "style.css").unwrap();
        assert_eq!(css.hash8.len(), 8);
        assert!(theme.asset(&css.hash8, "style.css").is_some());
        let wrong = if css.hash8 == "00000000" {
            "11111111"
        } else {
            "00000000"
        };
        assert!(theme.asset(wrong, "style.css").is_none());
        assert!(theme.asset(&css.hash8, "../theme.toml").is_none());
    }

    #[test]
    fn every_contract_template_renders() {
        let theme = Theme::load_builtin().unwrap();
        let tag_count =
            context! { name => "Hà Nội", slug => "ha-noi", url => "/tags/ha-noi", count => 2 };
        let cases = [
            (
                "index.html",
                context! { posts => vec![item()], lead => item(), page => page(), tags => vec![tag_count.clone()], ..base("vi") },
            ),
            (
                "post.html",
                context! {
                    post => context! {
                        title => "<b>Hi</b>", summary => "", slug => "hi", url => "/posts/hi",
                        published_at => "2026-12-01T23:30:00Z", body_html => "<p>Body</p>",
                        tags => vec![context! { name => "a<b", slug => "a-b", url => "/tags/a-b" }],
                        outline => vec![
                            context! { level => 2, id => "h-a", text => "A" },
                            context! { level => 2, id => "h-b", text => "B" },
                        ],
                        reading_minutes => 1, kind => "text", html => (),
                    },
                    older => context! { title => "Old", slug => "old", url => "/posts/old" },
                    newer => (),
                    preview => false,
                    ..base("en")
                },
            ),
            (
                "tag.html",
                context! { tag => context! { name => "Hà Nội", slug => "ha-noi" }, posts => vec![item()], page => page(), ..base("vi") },
            ),
            (
                "tags.html",
                context! { tags => vec![tag_count], ..base("en") },
            ),
            (
                "search.html",
                context! { query => "<q>", posts => vec![item()], page => page(), total => 1, ..base("en") },
            ),
            ("404.html", base("vi")),
        ];
        for (name, ctx) in cases {
            let out = theme
                .render(name, ctx)
                .unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert!(!out.contains("<script"), "{name}");
            assert!(!out.contains("<b>Hi</b>"), "{name} must escape");
        }
    }

    #[test]
    fn date_and_iso_use_site_zone_and_language() {
        let src = r#"{{ "2026-12-01T23:30:00Z"|date }} {{ "2026-12-01T23:30:00+00:00"|iso }}"#;
        assert_eq!(
            render_str(src, "vi").unwrap(),
            "2 tháng 12, 2026 2026-12-01T23:30:00Z"
        );
        assert_eq!(
            render_str(src, "en").unwrap(),
            "December 2, 2026 2026-12-01T23:30:00Z"
        );
    }

    #[test]
    fn t_uses_site_language() {
        assert_eq!(
            render_str(r#"{{ t("nav.posts") }}"#, "vi").unwrap(),
            "Bài viết"
        );
        assert_eq!(
            render_str(r#"{{ t("nav.posts") }}"#, "en").unwrap(),
            "Posts"
        );
    }

    #[test]
    fn t_falls_back_to_key_for_missing_string() {
        assert_eq!(
            render_str(r#"{{ t("no.such.key") }}"#, "en").unwrap(),
            "no.such.key"
        );
        // Logged once, still rendered every time.
        assert_eq!(
            render_str(r#"{{ t("no.such.key") }}"#, "en").unwrap(),
            "no.such.key"
        );
    }

    #[test]
    fn a_missing_string_is_logged_once_per_language() {
        let catalogs = Catalogs::parse("a = \"A\"", "a = \"A\"").unwrap();
        assert!(catalogs.first_missing("en", "x"));
        assert!(!catalogs.first_missing("en", "x"));
        assert!(catalogs.first_missing("vi", "x"));
        assert!(catalogs.first_missing("en", "y"));
    }

    #[test]
    fn date_and_iso_pass_bad_input_through() {
        for src in [
            r#"{{ "yesterday"|iso }}"#,
            r#"{{ "yesterday"|date }}"#,
            r#"{{ ""|iso }}{{ ""|date }}"#,
        ] {
            let out = render_str(src, "en").unwrap();
            assert!(!out.contains("tháng"), "{src}");
        }
        assert_eq!(
            render_str(r#"{{ "yesterday"|iso }}|{{ "yesterday"|date }}"#, "en").unwrap(),
            "yesterday|yesterday"
        );
        assert_eq!(render_str(r#"{{ ""|iso }}"#, "en").unwrap(), "");
    }

    #[test]
    fn t_fills_placeholders() {
        let out = render_str(r#"{{ t("post.minutes", n=4) }}"#, "vi").unwrap();
        assert_eq!(out, "4 phút đọc");
        let out = render_str(r#"{{ t("search.results", n=2, q="<x>") }}"#, "en").unwrap();
        assert_eq!(out, "Results for “&lt;x&gt;”: 2");
    }

    #[test]
    fn t_fills_placeholders_in_one_pass() {
        // A value that looks like a placeholder is printed as is.
        let out = render_str(r#"{{ t("search.results", n=2, q="{n}") }}"#, "en").unwrap();
        assert_eq!(out, "Results for “{n}”: 2");
        let out = render_str(r#"{{ t("search.results", q="{n}", n="{q}") }}"#, "en").unwrap();
        assert_eq!(out, "Results for “{n}”: {q}");
    }

    #[test]
    fn t_rejects_unused_values_and_unfilled_placeholders() {
        let err = render_str(r#"{{ t("post.minutes", n=1, m=2) }}"#, "en").unwrap_err();
        assert!(
            format!("{err:#}").contains("unknown keyword argument 'm'"),
            "{err:#}"
        );
        let err = render_str(r#"{{ t("post.minutes") }}"#, "en").unwrap_err();
        assert!(format!("{err:#}").contains("{n}"), "{err:#}");
        assert!(render_str(r#"{{ t("nav.posts", n=1) }}"#, "en").is_err());
    }

    #[test]
    fn fill_keeps_braces_that_are_not_placeholders() {
        let lookup = |_: &str| -> Result<Option<String>, Error> { Ok(None) };
        assert_eq!(fill("a { b } {} {", lookup).unwrap(), "a { b } {} {");
    }

    #[test]
    fn t_needs_site_in_context() {
        let theme = Theme::load_builtin().unwrap();
        assert!(
            theme
                .env
                .render_str(r#"{{ t("nav.posts") }}"#, context! {})
                .is_err()
        );
    }

    #[test]
    fn asset_url_is_hashed() {
        let out = render_str(r#"{{ asset_url("style.css") }}"#, "en").unwrap();
        let hash = out
            .strip_prefix("/assets/default/")
            .and_then(|rest| rest.strip_suffix("/style.css"))
            .unwrap();
        assert_eq!(hash.len(), 8);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(render_str(r#"{{ asset_url("nope.css") }}"#, "en").is_err());
    }

    fn with_manifest(manifest: &'static str) -> Vec<(String, Bytes)> {
        load::builtin_entries()
            .into_iter()
            .map(|(path, bytes)| {
                if path == "theme.toml" {
                    (path, Bytes::from_static(manifest.as_bytes()))
                } else {
                    (path, bytes)
                }
            })
            .collect()
    }

    #[test]
    fn theme_rejects_wrong_contract_version() {
        let files = with_manifest(
            "name = \"default\"\nversion = \"1.0.0\"\nfeatherpost = \"2\"\nlicense = \"MIT\"\n",
        );
        let err = Theme::from_entries(files, ThemeSource::Builtin).unwrap_err();
        assert!(err.to_string().contains("contract"), "{err}");
    }

    #[test]
    fn theme_rejects_missing_manifest_field_and_template() {
        let files = with_manifest("name = \"default\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n");
        let err = Theme::from_entries(files, ThemeSource::Builtin).unwrap_err();
        assert!(err.to_string().starts_with("theme.toml: "), "{err}");
        assert!(err.message.contains("version"), "{err}");
        let files = load::builtin_entries()
            .into_iter()
            .filter(|(path, _)| path != "templates/tags.html")
            .collect();
        let err = Theme::from_entries(files, ThemeSource::Builtin).unwrap_err();
        assert!(err.to_string().contains("tags.html"), "{err}");
    }

    #[test]
    fn catalogs_with_different_keys_are_refused() {
        let err = Catalogs::parse("a = \"A\"", "b = \"B\"").err().unwrap();
        assert_eq!(err.path.as_deref(), Some("locales/vi.toml"));
        let err = Catalogs::parse("a = 1", "a = \"A\"").err().unwrap();
        assert_eq!(err.path.as_deref(), Some("locales/en.toml"));
    }

    #[test]
    fn fuel_limit_stops_runaway_templates() {
        let theme = Theme::load_builtin().unwrap();
        let err = theme
            .env
            .render_str(
                "{% for i in range(100000) %}{% for j in range(100) %}{{ j }}{% endfor %}{% endfor %}",
                context! {},
            )
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::OutOfFuel);
    }

    #[test]
    fn large_blogs_render_within_the_fuel_limit() {
        let theme = Theme::load_builtin().unwrap();
        let tags: Vec<Value> = (0..10_000)
            .map(|i| {
                context! { name => format!("tag {i}"), slug => format!("t{i}"), url => format!("/tags/t{i}"), count => 1 }
            })
            .collect();
        let out = theme
            .render("tags.html", context! { tags => tags, ..base("en") })
            .unwrap();
        assert!(out.contains("t9999\">tag 9999"));

        let outline: Vec<Value> = (0..2_000)
            .map(
                |i| context! { level => 2, id => format!("h-{i}"), text => format!("Heading {i}") },
            )
            .collect();
        let out = theme
            .render(
                "post.html",
                context! {
                    post => context! {
                        title => "Long", summary => "", slug => "long", url => "/posts/long",
                        published_at => "2026-12-01T23:30:00Z", body_html => "<p>Body</p>",
                        tags => Vec::<Value>::new(), outline => outline, reading_minutes => 1,
                        kind => "text", html => (),
                    },
                    older => (), newer => (), preview => false,
                    ..base("en")
                },
            )
            .unwrap();
        assert!(out.contains("h-1999"));
    }

    #[test]
    fn every_post_font_has_a_rule_in_the_stylesheet() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/default");
        let css = std::fs::read_to_string(root.join("assets/style.css")).unwrap();
        // Families with files in the theme; the rest are fallback stacks only.
        let shipped = ["Literata", "Be Vietnam Pro", "Inter", "Source Serif 4"];
        for (name, class) in crate::render::doc::FONTS {
            assert!(
                css.contains(&format!(".{class} {{")),
                "no rule for .{class}"
            );
            if shipped.contains(name) {
                assert!(
                    css.contains(&format!("font-family: \"{name}\";")),
                    "no @font-face for {name}"
                );
            }
        }
    }

    #[test]
    fn every_builtin_file_is_listed() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/default");
        let mut on_disk = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let rel = path.strip_prefix(&root).unwrap();
                    on_disk.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        on_disk.sort();
        let mut listed: Vec<String> = BUILTIN.iter().map(|(p, _)| p.to_string()).collect();
        listed.sort();
        assert_eq!(on_disk, listed);
    }
}
