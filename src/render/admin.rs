//! Admin templates (minijinja, embedded in the binary) and static assets.

use std::borrow::Cow;
use std::sync::LazyLock;

use minijinja::value::Kwargs;
use minijinja::{Environment, Error, ErrorKind, State, UndefinedBehavior, Value};

use crate::render::fnv1a64;
use crate::render::i18n::{self, Locale};

/// A static file embedded in the binary and served under `/admin/assets/`.
pub struct Asset {
    pub name: &'static str,
    pub content_type: &'static str,
    pub bytes: Cow<'static, [u8]>,
    /// FNV-1a 64 hash of `bytes`, used to bust browser caches.
    pub version: u64,
}

impl Asset {
    fn new(name: &'static str, content_type: &'static str, bytes: Cow<'static, [u8]>) -> Self {
        let version = fnv1a64(&bytes);
        Self {
            name,
            content_type,
            bytes,
            version,
        }
    }

    /// The version as it appears in URLs and `ETag`s.
    pub fn version_hex(&self) -> String {
        format!("{:016x}", self.version)
    }
}

macro_rules! font {
    ($file:literal) => {
        (
            concat!("fonts/", $file),
            include_bytes!(concat!("../../assets/admin/fonts/", $file)) as &[u8],
        )
    };
}

static ASSETS: LazyLock<Vec<Asset>> = LazyLock::new(|| {
    let fonts: [(&'static str, &'static [u8]); 12] = [
        font!("be-vietnam-pro-vietnamese-400-normal.woff2"),
        font!("be-vietnam-pro-vietnamese-500-normal.woff2"),
        font!("be-vietnam-pro-vietnamese-600-normal.woff2"),
        font!("be-vietnam-pro-vietnamese-700-normal.woff2"),
        font!("be-vietnam-pro-latin-ext-400-normal.woff2"),
        font!("be-vietnam-pro-latin-ext-500-normal.woff2"),
        font!("be-vietnam-pro-latin-ext-600-normal.woff2"),
        font!("be-vietnam-pro-latin-ext-700-normal.woff2"),
        font!("be-vietnam-pro-latin-400-normal.woff2"),
        font!("be-vietnam-pro-latin-500-normal.woff2"),
        font!("be-vietnam-pro-latin-600-normal.woff2"),
        font!("be-vietnam-pro-latin-700-normal.woff2"),
    ];
    let mut assets: Vec<Asset> = fonts
        .into_iter()
        .map(|(name, bytes)| Asset::new(name, "font/woff2", Cow::Borrowed(bytes)))
        .collect();
    // The arrow of every select, light and dark. A file, not a `data:` URL:
    // the admin Content-Security-Policy only loads images from the site.
    for (name, bytes) in [
        (
            "select-arrow.svg",
            include_bytes!("../../assets/admin/select-arrow.svg") as &[u8],
        ),
        (
            "select-arrow-dark.svg",
            include_bytes!("../../assets/admin/select-arrow-dark.svg"),
        ),
        // The tab icon: the logo, ink on a light browser theme, white on a dark one.
        (
            "favicon.svg",
            include_bytes!("../../assets/admin/favicon.svg"),
        ),
    ] {
        assets.push(Asset::new(name, "image/svg+xml", Cow::Borrowed(bytes)));
    }
    // Give every font and image URL in the stylesheet its content hash, so
    // they can be cached forever like the stylesheet itself.
    let mut css = include_str!("../../assets/admin/admin.css").to_string();
    for font in &assets {
        css = css.replace(
            &format!("url(\"{}\")", font.name),
            &format!("url(\"{}?v={}\")", font.name, font.version_hex()),
        );
    }
    // The editor and import bundles are built by `build.rs` from `web/dist`
    // (or a stub).
    for (name, content_type, bytes) in [
        (
            "admin.js",
            "text/javascript; charset=utf-8",
            include_bytes!(concat!(env!("OUT_DIR"), "/web/admin.js")) as &[u8],
        ),
        (
            "editor.js",
            "text/javascript; charset=utf-8",
            include_bytes!(concat!(env!("OUT_DIR"), "/web/editor.js")),
        ),
        (
            "editor.css",
            "text/css; charset=utf-8",
            include_bytes!(concat!(env!("OUT_DIR"), "/web/editor.css")),
        ),
        (
            "import.js",
            "text/javascript; charset=utf-8",
            include_bytes!(concat!(env!("OUT_DIR"), "/web/import.js")),
        ),
    ] {
        assets.push(Asset::new(name, content_type, Cow::Borrowed(bytes)));
    }
    assets.push(Asset::new(
        "admin.css",
        "text/css; charset=utf-8",
        Cow::Owned(css.into_bytes()),
    ));
    assets
});

/// Look up an embedded admin asset by its exact name (e.g. `fonts/x.woff2`).
pub fn asset(name: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|a| a.name == name)
}

/// The admin template environment.
pub struct AdminTemplates {
    env: Environment<'static>,
}

const TEMPLATES: &[(&str, &str)] = &[
    (
        "macros.html",
        include_str!("../../templates/admin/macros.html"),
    ),
    (
        "layout.html",
        include_str!("../../templates/admin/layout.html"),
    ),
    (
        "dashboard.html",
        include_str!("../../templates/admin/dashboard.html"),
    ),
    ("more.html", include_str!("../../templates/admin/more.html")),
    (
        "error.html",
        include_str!("../../templates/admin/error.html"),
    ),
    (
        "notifications.html",
        include_str!("../../templates/admin/notifications.html"),
    ),
    (
        "auth_layout.html",
        include_str!("../../templates/admin/auth_layout.html"),
    ),
    (
        "setup.html",
        include_str!("../../templates/admin/setup.html"),
    ),
    (
        "login.html",
        include_str!("../../templates/admin/login.html"),
    ),
    (
        "settings.html",
        include_str!("../../templates/admin/settings.html"),
    ),
    ("blog.html", include_str!("../../templates/admin/blog.html")),
    (
        "blog_about.html",
        include_str!("../../templates/admin/blog_about.html"),
    ),
    (
        "portfolio.html",
        include_str!("../../templates/admin/portfolio.html"),
    ),
    (
        "themes.html",
        include_str!("../../templates/admin/themes.html"),
    ),
    (
        "theme_store.html",
        include_str!("../../templates/admin/theme_store.html"),
    ),
    (
        "posts.html",
        include_str!("../../templates/admin/posts.html"),
    ),
    (
        "editor.html",
        include_str!("../../templates/admin/editor.html"),
    ),
    (
        "revisions.html",
        include_str!("../../templates/admin/revisions.html"),
    ),
    (
        "purge.html",
        include_str!("../../templates/admin/purge.html"),
    ),
    (
        "site_reset.html",
        include_str!("../../templates/admin/site_reset.html"),
    ),
    (
        "html_new.html",
        include_str!("../../templates/admin/html_new.html"),
    ),
    (
        "html_post.html",
        include_str!("../../templates/admin/html_post.html"),
    ),
    (
        "import_drop.html",
        include_str!("../../templates/admin/import_drop.html"),
    ),
    (
        "import_upload.html",
        include_str!("../../templates/admin/import_upload.html"),
    ),
    (
        "import_report.html",
        include_str!("../../templates/admin/import_report.html"),
    ),
    (
        "media.html",
        include_str!("../../templates/admin/media.html"),
    ),
    (
        "media_delete.html",
        include_str!("../../templates/admin/media_delete.html"),
    ),
    (
        "storage.html",
        include_str!("../../templates/admin/storage.html"),
    ),
    (
        "storage_tool.html",
        include_str!("../../templates/admin/storage_tool.html"),
    ),
    (
        "backups.html",
        include_str!("../../templates/admin/backups.html"),
    ),
    (
        "audit.html",
        include_str!("../../templates/admin/audit.html"),
    ),
    (
        "stats_chart.html",
        include_str!("../../templates/admin/stats_chart.html"),
    ),
    (
        "stats.html",
        include_str!("../../templates/admin/stats.html"),
    ),
    (
        "post_stats.html",
        include_str!("../../templates/admin/post_stats.html"),
    ),
    (
        "export.html",
        include_str!("../../templates/admin/export.html"),
    ),
    (
        "users.html",
        include_str!("../../templates/admin/users.html"),
    ),
    (
        "users_person.html",
        include_str!("../../templates/admin/users_person.html"),
    ),
    (
        "invite.html",
        include_str!("../../templates/admin/invite.html"),
    ),
    (
        "reset.html",
        include_str!("../../templates/admin/reset.html"),
    ),
];

impl AdminTemplates {
    /// Compile every embedded admin template.
    pub fn new() -> Result<Self, Error> {
        let mut env = Environment::new();
        // A typo in a template (unknown icon, missing variable) must fail loudly.
        env.set_undefined_behavior(UndefinedBehavior::Strict);
        for (name, source) in TEMPLATES {
            env.add_template(name, source)?;
        }
        env.add_function("t", t);
        env.add_function("asset_url", asset_url);
        env.add_filter("size", size);
        // Every admin page may link the source of the running version.
        env.add_global("source_url", SOURCE_URL);
        Ok(Self { env })
    }

    /// Render a template by name.
    pub fn render(&self, name: &str, ctx: Value) -> Result<String, Error> {
        self.env.get_template(name)?.render(ctx)
    }
}

/// Template function `t(key, name=value, ...)`: translate into the `locale`
/// of the render context, replacing `{name}` with each named argument.
fn t(state: &State, key: &str, args: Kwargs) -> Result<String, Error> {
    let locale = state
        .lookup("locale")
        .and_then(|v| v.as_str().and_then(Locale::from_code))
        .unwrap_or(Locale::En);
    let mut text = i18n::translate(locale, key)
        .map(str::to_string)
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("missing translation {key:?} for {}", locale.code()),
            )
        })?;
    for name in args.args() {
        let value: Value = args.get(name)?;
        text = text.replace(&format!("{{{name}}}"), &value.to_string());
    }
    Ok(text)
}

/// Template filter `bytes|size`: a size in decimal units with the
/// separator of the render context's `locale` (`7,2 GB`, `3 MB`).
fn size(state: &State, bytes: u64) -> String {
    let locale = state
        .lookup("locale")
        .and_then(|v| v.as_str().and_then(Locale::from_code))
        .unwrap_or(Locale::En);
    i18n::format_bytes(locale, bytes)
}

/// The source of the running version (AGPL-3.0 §13): the `repository` of
/// Cargo.toml at the tag `v{VERSION}`. A fork that changes the code points
/// `repository` at its own source.
pub const SOURCE_URL: &str = concat!(
    env!("CARGO_PKG_REPOSITORY"),
    "/tree/v",
    env!("CARGO_PKG_VERSION")
);

/// Template function `asset_url(name)`: cache-busting URL of an admin asset.
/// Marked safe: built only from registered asset names and a hex hash.
fn asset_url(name: &str) -> Result<Value, Error> {
    asset(name)
        .map(|a| Value::from_safe_string(format!("/admin/assets/{}?v={}", a.name, a.version_hex())))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("unknown asset {name:?}"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use minijinja::context;

    fn render_str(src: &str, ctx: minijinja::Value) -> Result<String, minijinja::Error> {
        AdminTemplates::new().unwrap().env.render_str(src, ctx)
    }

    #[test]
    fn t_interpolates_named_args() {
        let src = r#"{{ t("login.locked", minutes=3) }}"#;
        let out = render_str(src, context! { locale => "vi" }).unwrap();
        assert_eq!(out, "Thử quá nhiều lần. Hãy thử lại sau 3 phút.");
        let out = render_str(src, context! { locale => "en" }).unwrap();
        assert_eq!(out, "Too many attempts. Try again in 3 min.");
    }

    #[test]
    fn size_uses_the_locale_separator() {
        let src = "{{ 7200000000|size }}";
        assert_eq!(
            render_str(src, context! { locale => "vi" }).unwrap(),
            "7,2 GB"
        );
        assert_eq!(
            render_str(src, context! { locale => "en" }).unwrap(),
            "7.2 GB"
        );
    }

    #[test]
    fn t_translates_by_locale() {
        let out = render_str(r#"{{ t("nav.dashboard") }}"#, context! { locale => "vi" }).unwrap();
        assert_eq!(out, "Tổng quan");
        let out = render_str(r#"{{ t("nav.dashboard") }}"#, context! { locale => "en" }).unwrap();
        assert_eq!(out, "Overview");
    }

    #[test]
    fn unknown_icon_name_errors() {
        let src = r#"{% from "macros.html" import icon %}{{ icon("nope") }}"#;
        assert!(render_str(src, context! { locale => "en" }).is_err());
    }

    #[test]
    fn t_missing_key_errors() {
        assert!(render_str(r#"{{ t("nope.nope") }}"#, context! { locale => "en" }).is_err());
    }

    #[test]
    fn autoescape_is_on_for_html_templates() {
        let templates = AdminTemplates::new().unwrap();
        let out = templates
            .render(
                "layout.html",
                context! {
                    locale => "en\"><script>x</script>",
                    color_mode => "system",
                    active => "dashboard",
                },
            )
            .unwrap();
        assert!(!out.contains("<script>"));
        assert!(out.contains("&lt;script&gt;"));
    }

    #[test]
    fn asset_url_has_version() {
        let out = render_str(r#"{{ asset_url("admin.css") }}"#, context! {}).unwrap();
        let version = out.strip_prefix("/admin/assets/admin.css?v=").unwrap();
        assert_eq!(version.len(), 16);
        assert!(version.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(render_str(r#"{{ asset_url("nope.css") }}"#, context! {}).is_err());
    }

    #[test]
    fn every_font_file_is_registered() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/admin/fonts");
        let mut count = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name.ends_with(".woff2") {
                let found = asset(&format!("fonts/{name}")).unwrap();
                assert_eq!(found.content_type, "font/woff2");
                count += 1;
            }
        }
        assert_eq!(count, 12);
    }

    #[test]
    fn select_arrows_are_same_origin_files_with_hashed_urls() {
        let css = std::str::from_utf8(&asset("admin.css").unwrap().bytes).unwrap();
        for name in ["select-arrow.svg", "select-arrow-dark.svg"] {
            let found = asset(name).unwrap();
            assert_eq!(found.content_type, "image/svg+xml");
            let url = format!("url(\"{name}?v={}\")", found.version_hex());
            assert!(css.contains(&url), "{url}");
        }
        assert!(!css.contains("data:image"));
    }

    #[test]
    fn favicon_is_the_logo_for_light_and_dark_tabs() {
        let icon = asset("favicon.svg").unwrap();
        assert_eq!(icon.content_type, "image/svg+xml");
        let svg = std::str::from_utf8(&icon.bytes).unwrap();
        let macros = include_str!("../../templates/admin/macros.html");
        let path = svg
            .split(" d=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        assert!(
            macros.contains(path),
            "the favicon path differs from the logo macro"
        );
        assert!(svg.contains("#15171c") && svg.contains("prefers-color-scheme:dark"));
    }

    #[test]
    fn unknown_asset_is_none() {
        assert!(asset("../Cargo.toml").is_none());
        assert!(asset("admin.css\0").is_none());
    }
}
