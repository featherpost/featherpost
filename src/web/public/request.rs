//! What every public page starts from: the request's site settings, base
//! URL and theme, and the context every theme template receives.

use std::sync::Arc;

use axum::http::{HeaderMap, header};
use minijinja::value::Serde;
use minijinja::{Value, context};

use super::{about, color_scheme, portfolio, render, theme_preview, url};
use crate::app::AppState;
use crate::config::Config;
use crate::error::AppError;
use crate::render::fonts::FontChoice;
use crate::services;
use crate::services::settings::Site;
use crate::services::site_images::Branding;
use fp_theme::Theme;
use fp_theme::color_scheme::{ColorScheme, color_scheme_value};

/// The menu section a path belongs to, for marking the current menu item:
/// `posts` (the post list, its pages and single posts), `tags`, `search`,
/// `about`, or `home` for the front page.
pub fn section(path: &str) -> &'static str {
    if path == "/posts" || path.starts_with("/posts/") || path.starts_with("/page/") {
        "posts"
    } else if path == "/tags" || path.starts_with("/tags/") {
        "tags"
    } else if path == "/search" {
        "search"
    } else if path == about::PATH {
        "about"
    } else {
        "home"
    }
}

/// Absolute base URL of the blog, without a trailing slash:
/// `https://{PUBLIC_HOST}` in split and single mode, `http://{Host}` locally.
/// The local Host header ends up in URLs, so it is lowercased and used only
/// when it starts with a letter, a digit or `[` and holds nothing but
/// letters, digits and `. : - [ ]`; otherwise the base is `http://localhost`.
pub(crate) fn base_url(cfg: &Config, host: Option<&str>) -> String {
    match cfg.public_origin() {
        Some(origin) => origin,
        None => {
            let host = host
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| {
                    h.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
                        && h.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '[' | ']')
                        })
                })
                .unwrap_or_else(|| "localhost".to_string());
            format!("http://{host}")
        }
    }
}

/// The site settings, base URL and theme of one request. The theme is
/// taken once, so a concurrent activation cannot mix two themes in a page;
/// during a theme preview it is the preview theme.
pub(super) struct Request {
    pub(super) site: Site,
    branding: Branding,
    pub(super) fonts: FontChoice,
    pub(super) base: String,
    pub(super) theme: Arc<Theme>,
    /// The saved options of `theme`'s name.
    options: serde_json::Value,
    /// Whether the About page is live: the menu and the sitemap list it.
    pub(super) about_published: bool,
    /// The portfolio's address for the menu, while it is live and the owner
    /// wants it there. A path on the blog, or on the page's own domain a
    /// whole address, which the blog's sitemap leaves out.
    pub(super) portfolio_url: Option<String>,
    /// The reader's choice of a light or dark page.
    scheme: Option<ColorScheme>,
}

impl Request {
    pub(super) async fn load(state: &AppState, headers: &HeaderMap) -> Result<Self, AppError> {
        let site = services::settings::site(&state.db).await?;
        let branding = services::site_images::branding(&state.db).await?;
        let fonts = services::fonts::choice(&state.db).await?;
        let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
        let base = base_url(&state.cfg, host);
        let theme = theme_preview::current().unwrap_or_else(|| state.theme());
        let options = services::themes::saved_options(&state.db.read, theme.name()).await?;
        let about_published = services::about::is_published(&state.db).await?;
        let portfolio_url = if services::portfolio::in_menu(&state.db).await? {
            Some(portfolio::menu_url(state).await?)
        } else {
            None
        };
        Ok(Self {
            site,
            branding,
            fonts,
            base,
            theme,
            options,
            about_published,
            portfolio_url,
            scheme: color_scheme::chosen(headers),
        })
    }

    /// The context every theme template receives (`site`, `nav`, `section`,
    /// `canonical`, `theme_name`, `year`, `options`, `color_scheme`) for the
    /// page at `path`; page handlers add their own variables to it.
    pub(super) fn ctx(&self, path: &str) -> Value {
        let Self {
            site,
            branding,
            fonts,
            base,
            ..
        } = self;
        let year = site.timezone.to_datetime(jiff::Timestamp::now()).year();
        context! {
            site => context! {
                title => site.title.as_str(),
                description => site.description.as_str(),
                language => site.language.code(),
                timezone_name => site.timezone_name.as_str(),
                base_url => url(base.clone()),
                fonts => context! {
                    heading => fonts.heading.map(|f| f.name),
                    body => fonts.body.map(|f| f.name),
                    scale => fonts.scale.code(),
                },
                logo => branding.logo.as_ref().map(|logo| context! {
                    url => url(logo.url()),
                    width => logo.width,
                    height => logo.height,
                }),
                icon => branding.icon.as_ref().map(|icon| context! {
                    url => url(icon.url()),
                    // A server constant (`image/png`…): safe, so `/` is not escaped.
                    type => Value::from_safe_string(icon.format.content_type().to_string()),
                }),
                cover => branding.cover.as_ref().map(|cover| context! {
                    url => url(cover.url()),
                    width => cover.width,
                    height => cover.height,
                    position => branding.cover_position.as_str(),
                    share_url => url(format!("{base}{}", cover.url())),
                }),
            },
            nav => context! {
                home => url("/".to_string()),
                posts => url("/posts".to_string()),
                tags => url("/tags".to_string()),
                about => self.about_published.then(|| url(about::PATH.to_string())),
                portfolio => self.portfolio_url.clone().map(url),
                search => url("/search".to_string()),
                feed => url("/feed.xml".to_string()),
            },
            section => section(path.split('?').next().unwrap_or(path)),
            canonical => url(format!("{base}{path}")),
            theme_name => self.theme.name(),
            year => year,
            options => Value::from(Serde(self.theme.resolve_options(&self.options))),
            color_scheme => self.color_scheme(path),
        }
    }

    /// `color_scheme` of the contract for the page at `path`, where the
    /// button brings the reader back to. A preview's policy sends no form,
    /// so it has no button.
    pub(super) fn color_scheme(&self, path: &str) -> Value {
        let can_choose = !path.starts_with("/preview/");
        color_scheme_value(self.scheme, url(path.to_string()), can_choose)
    }

    /// Render `template` with this request's theme (see [`render`]).
    pub(super) async fn render(
        &self,
        state: &AppState,
        template: &str,
        ctx: Value,
    ) -> Result<String, AppError> {
        render(state, self, template, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(vars: &[(&str, &str)]) -> Config {
        let map: std::collections::HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| map.get(k).cloned()).unwrap()
    }

    #[test]
    fn base_url_by_mode() {
        let split = config(&[
            ("DEPLOY_MODE", "split"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("ADMIN_HOST", "admin.example.com"),
            ("PAGES_HOST", "pages.example.com"),
            ("SESSION_SECRET", &"ab".repeat(32)),
        ]);
        assert_eq!(
            base_url(&split, Some("evil.test")),
            "https://blog.example.com"
        );
        let local = config(&[]);
        assert_eq!(
            base_url(&local, Some("127.0.0.1:8080")),
            "http://127.0.0.1:8080"
        );
        assert_eq!(base_url(&local, Some("Blog.Local")), "http://blog.local");
        assert_eq!(base_url(&local, Some("[::1]:3000")), "http://[::1]:3000");
        assert_eq!(base_url(&local, None), "http://localhost");
        for bad in [
            "a/b",
            "a b",
            "x\"><script>",
            "",
            "a@b",
            "é.test",
            ":",
            ":80",
            "-",
            ".",
            "]",
        ] {
            assert_eq!(base_url(&local, Some(bad)), "http://localhost", "{bad}");
        }
    }
}
