//! Public themes: manifest, templates, string catalogs and hashed assets
//! (theme contract v1, docs/themes.md). The built-in default theme is
//! embedded in the binary.
//!
//! Site settings change at runtime, so nothing about the site lives in the
//! template environment: every render gets a `site` value, and `t()`,
//! `date` and `iso` read the language and time zone from it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{Context, bail};
use bytes::Bytes;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use minijinja::value::Kwargs;
use minijinja::{Environment, Error, ErrorKind, State, UndefinedBehavior, Value};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::render::dates::{SiteLanguage, public_date};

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
            include_bytes!(concat!("../../themes/default/", $path)) as &[u8],
        )
    };
}

/// The built-in default theme, embedded at compile time.
const BUILTIN: &[ThemeFile] = &[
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

/// `theme.toml`.
#[derive(Deserialize)]
struct Manifest {
    name: String,
    version: String,
    featherpost: String,
    license: String,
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
    name: String,
    version: String,
    env: Environment<'static>,
    assets: Vec<ThemeAsset>,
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
    /// Load the embedded default theme. A failure is a programming error.
    pub fn load_builtin() -> anyhow::Result<Theme> {
        Self::from_files(BUILTIN)
    }

    /// Load a theme from its files (paths relative to the theme directory).
    fn from_files(files: &[ThemeFile]) -> anyhow::Result<Theme> {
        let file = |path: &str| files.iter().find(|(p, _)| *p == path).map(|(_, b)| *b);
        let text = |path: &str| -> anyhow::Result<&'static str> {
            let bytes = file(path).with_context(|| format!("theme file {path} is missing"))?;
            std::str::from_utf8(bytes).with_context(|| format!("{path} is not UTF-8"))
        };

        let manifest: Manifest = toml::from_str(text("theme.toml")?).context("bad theme.toml")?;
        for (field, value) in [
            ("name", &manifest.name),
            ("version", &manifest.version),
            ("license", &manifest.license),
        ] {
            if value.trim().is_empty() {
                bail!("theme.toml: {field} is empty");
            }
        }
        if !manifest
            .name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            bail!("theme.toml: name must be lowercase letters, digits and '-'");
        }
        if manifest.featherpost != CONTRACT_VERSION {
            bail!(
                "theme {} targets contract {:?}, this build supports {CONTRACT_VERSION:?}",
                manifest.name,
                manifest.featherpost
            );
        }

        let catalogs = Arc::new(Catalogs::parse(
            text("locales/en.toml")?,
            text("locales/vi.toml")?,
        )?);

        let assets = load_assets(&manifest.name, files)?;
        let urls: HashMap<String, String> = assets
            .iter()
            .map(|a| {
                let url = format!("/assets/{}/{}/{}", manifest.name, a.hash8, a.path);
                (a.path.clone(), url)
            })
            .collect();

        let mut env = Environment::new();
        // Our own templates: any undefined variable is a bug and must fail.
        env.set_undefined_behavior(UndefinedBehavior::Strict);
        env.set_fuel(Some(FUEL_PER_RENDER));
        for (path, _) in files {
            if let Some(name) = path.strip_prefix("templates/") {
                env.add_template(name, text(path)?)
                    .with_context(|| format!("template {name} does not compile"))?;
            }
        }
        for name in CONTRACT_TEMPLATES {
            if file(&format!("templates/{name}")).is_none() {
                bail!("theme {} lacks template {name}", manifest.name);
            }
        }
        env.add_function("t", move |state: &State, key: &str, args: Kwargs| {
            catalogs.t(state, key, args)
        });
        env.add_function("asset_url", move |path: &str| -> Result<Value, Error> {
            urls.get(path)
                // Built from the theme name, a hex hash and a known asset path.
                .map(|url| Value::from_safe_string(url.clone()))
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidOperation,
                        format!("unknown theme asset {path:?}"),
                    )
                })
        });
        env.add_filter("date", date_filter);
        env.add_filter("iso", iso_filter);

        Ok(Theme {
            name: manifest.name,
            version: manifest.version,
            env,
            assets,
        })
    }

    /// The theme's name (its URL segment under `/assets/`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Render a contract template with `ctx` (which must hold `site`).
    pub fn render(&self, template: &str, ctx: Value) -> Result<String, ThemeError> {
        Ok(self.env.get_template(template)?.render(ctx)?)
    }

    /// The asset at `path`, only when `hash8` is its current hash.
    pub fn asset(&self, hash8: &str, path: &str) -> Option<&ThemeAsset> {
        self.assets
            .iter()
            .find(|a| a.path == path && a.hash8 == hash8)
    }
}

/// Read `assets/*`, hash every file and point stylesheet `url("...")`
/// references at the hashed URLs (other files first, so a stylesheet's own
/// hash covers the URLs it contains).
fn load_assets(theme: &str, files: &[ThemeFile]) -> anyhow::Result<Vec<ThemeAsset>> {
    let mut assets = Vec::new();
    let mut stylesheets = Vec::new();
    for (path, bytes) in files {
        let Some(path) = path.strip_prefix("assets/") else {
            continue;
        };
        let content_type = content_type(path)
            .with_context(|| format!("theme asset {path}: unsupported file type"))?;
        if path.ends_with(".css") {
            stylesheets.push((path, content_type, *bytes));
        } else {
            assets.push(ThemeAsset::new(
                path.to_string(),
                content_type,
                Bytes::from_static(bytes),
            ));
        }
    }
    for (path, content_type, bytes) in stylesheets {
        let mut css = std::str::from_utf8(bytes)
            .with_context(|| format!("{path} is not UTF-8"))?
            .to_string();
        css = rewrite_css_urls(&css, theme, &assets);
        assets.push(ThemeAsset::new(
            path.to_string(),
            content_type,
            Bytes::from(css.into_bytes()),
        ));
    }
    Ok(assets)
}

/// Point every `url(...)` in `css` that names a theme asset at the asset's
/// hashed URL. Quoted with `"` or `'`, or not quoted at all; `data:`,
/// `http(s):`, `//` and `#` references and unknown paths stay as written.
fn rewrite_css_urls(css: &str, theme: &str, assets: &[ThemeAsset]) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("url(") {
        let (before, after) = rest.split_at(start + "url(".len());
        out.push_str(before);
        let Some(close) = after.find(')') else {
            rest = after;
            break;
        };
        let inner = after[..close].trim();
        let target = inner
            .strip_prefix('"')
            .and_then(|i| i.strip_suffix('"'))
            .or_else(|| inner.strip_prefix('\'').and_then(|i| i.strip_suffix('\'')))
            .unwrap_or(inner);
        let external = ["data:", "http:", "https:", "//", "#"]
            .iter()
            .any(|prefix| target.to_ascii_lowercase().starts_with(prefix));
        match assets.iter().find(|a| !external && a.path == target) {
            Some(asset) => out.push_str(&format!(
                "\"/assets/{theme}/{}/{}\"",
                asset.hash8, asset.path
            )),
            None => out.push_str(&after[..close]),
        }
        rest = &after[close..];
    }
    out.push_str(rest);
    out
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

/// Content type of a theme asset by extension; `None` for anything else.
fn content_type(path: &str) -> Option<&'static str> {
    let (_, ext) = path.rsplit_once('.')?;
    Some(match ext {
        "css" => "text/css; charset=utf-8",
        "woff2" => "font/woff2",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "txt" => "text/plain; charset=utf-8",
        _ => return None,
    })
}

/// The theme's strings in both site languages.
struct Catalogs {
    en: HashMap<String, String>,
    vi: HashMap<String, String>,
    /// Missing keys already logged, so each is logged once.
    missing: Mutex<HashSet<(&'static str, String)>>,
}

impl Catalogs {
    fn parse(en: &str, vi: &str) -> anyhow::Result<Self> {
        let en: HashMap<String, String> = toml::from_str(en).context("bad locales/en.toml")?;
        let vi: HashMap<String, String> = toml::from_str(vi).context("bad locales/vi.toml")?;
        let en_keys: BTreeSet<&String> = en.keys().collect();
        let vi_keys: BTreeSet<&String> = vi.keys().collect();
        if en_keys != vi_keys {
            let diff: Vec<&&String> = en_keys.symmetric_difference(&vi_keys).collect();
            bail!("locales/en.toml and vi.toml differ in keys: {diff:?}");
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
                        reading_minutes => 1,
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

    fn asset(path: &str, hash8: &str) -> ThemeAsset {
        ThemeAsset {
            path: path.to_string(),
            content_type: "font/woff2",
            bytes: Bytes::new(),
            hash8: hash8.to_string(),
        }
    }

    #[test]
    fn css_urls_are_rewritten_in_every_quoting_form() {
        let assets = [asset("fonts/a.woff2", "11111111")];
        let hashed = r#"url("/assets/t/11111111/fonts/a.woff2")"#;
        for src in [
            r#"url("fonts/a.woff2")"#,
            "url('fonts/a.woff2')",
            "url(fonts/a.woff2)",
            "url( fonts/a.woff2 )",
        ] {
            let css = format!("a {{ src: {src} format(\"woff2\"); }}");
            assert_eq!(
                rewrite_css_urls(&css, "t", &assets),
                format!("a {{ src: {hashed} format(\"woff2\"); }}"),
                "{src}"
            );
        }
    }

    #[test]
    fn css_urls_that_are_not_theme_assets_stay() {
        let assets = [asset("fonts/a.woff2", "11111111")];
        let css = r##"a { b: url(data:image/png;base64,AAAA) url("https://x.example/a.woff2")
            url('//x.example/a') url(#frag) url(HTTP://x.example/a) url(fonts/missing.woff2) url(unclosed"##;
        assert_eq!(rewrite_css_urls(css, "t", &assets), css);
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

    fn with_manifest(manifest: &'static str) -> Vec<ThemeFile> {
        BUILTIN
            .iter()
            .map(|&(path, bytes)| {
                if path == "theme.toml" {
                    (path, manifest.as_bytes())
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
        let err = Theme::from_files(&files).unwrap_err();
        assert!(format!("{err:#}").contains("contract"), "{err:#}");
    }

    #[test]
    fn theme_rejects_missing_manifest_field_and_template() {
        let files = with_manifest("name = \"default\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n");
        assert!(Theme::from_files(&files).is_err());
        let files: Vec<ThemeFile> = BUILTIN
            .iter()
            .copied()
            .filter(|(path, _)| *path != "templates/tags.html")
            .collect();
        let err = Theme::from_files(&files).unwrap_err();
        assert!(format!("{err:#}").contains("tags.html"), "{err:#}");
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
