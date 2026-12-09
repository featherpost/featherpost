//! Public blog routes, rendered through the theme (docs/themes.md).

mod assets;
mod feeds;
pub(crate) mod headers;
mod home;
mod posts;
mod search;
mod tags;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use minijinja::{Value, context};

use crate::app::AppState;
use crate::config::{Config, DeployMode};
use crate::error::AppError;
use crate::services;
use crate::services::posts::PostListItem;
use crate::services::settings::Site;

/// Every public route. Unknown paths get the theme's 404 page.
pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(home::routes())
        .merge(posts::routes())
        .merge(tags::routes())
        .merge(search::routes())
        .merge(assets::routes())
        .merge(feeds::routes())
        .fallback(fallback)
}

/// The context every theme template receives (`site`, `nav`, `canonical`,
/// `theme_name`, `year`); page handlers add their own variables to it.
pub fn base_ctx(state: &AppState, site: &Site, base_url: &str, path: &str) -> Value {
    let year = site.timezone.to_datetime(jiff::Timestamp::now()).year();
    context! {
        site => context! {
            title => site.title.as_str(),
            description => site.description.as_str(),
            language => site.language.code(),
            timezone_name => site.timezone_name.as_str(),
            base_url => url(base_url.to_string()),
        },
        nav => context! {
            home => url("/".to_string()),
            tags => url("/tags".to_string()),
            search => url("/search".to_string()),
            feed => url("/feed.xml".to_string()),
        },
        canonical => url(format!("{base_url}{path}")),
        theme_name => state.theme.name(),
        year => year,
    }
}

/// A URL for an `href`. Callers must pass server-built paths and URLs only
/// (a path they assembled, or the base URL from the configuration), never a
/// URL a visitor or author supplied: a `javascript:` or other absolute URL
/// would pass through unchanged. Escaping would turn every `/` into
/// `&#x2f;`, so a URL with none of `< > " '`, whitespace or control
/// characters is passed as is, with only `&` written as `&amp;` (a query
/// string); anything else is escaped like other text.
fn url(text: String) -> Value {
    if text
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '\'') || c.is_whitespace() || c.is_control())
    {
        Value::from(text)
    } else {
        Value::from_safe_string(text.replace('&', "&amp;"))
    }
}

/// Absolute base URL of the blog, without a trailing slash:
/// `https://{PUBLIC_HOST}` in split and single mode, `http://{Host}` locally.
/// The local Host header ends up in URLs, so it is lowercased and used only
/// when it holds nothing but letters, digits and `. : - [ ]`; otherwise the
/// base is `http://localhost`.
pub(crate) fn base_url(cfg: &Config, host: Option<&str>) -> String {
    match (cfg.mode, cfg.public_host.as_deref()) {
        (DeployMode::Split | DeployMode::Single, Some(public)) => format!("https://{public}"),
        _ => {
            let host = host
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| {
                    !h.is_empty()
                        && h.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '[' | ']')
                        })
                })
                .unwrap_or_else(|| "localhost".to_string());
            format!("http://{host}")
        }
    }
}

/// The site settings and base URL of one request.
struct Request {
    site: Site,
    base: String,
}

impl Request {
    async fn load(state: &AppState, headers: &HeaderMap) -> Result<Self, AppError> {
        let site = services::settings::site(&state.db).await?;
        let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
        let base = base_url(&state.cfg, host);
        Ok(Self { site, base })
    }

    /// [`base_ctx`] for the page at `path`.
    fn ctx(&self, state: &AppState, path: &str) -> Value {
        base_ctx(state, &self.site, &self.base, path)
    }
}

/// A post in a list (`PostItem` of the contract).
fn post_item(item: &PostListItem) -> Value {
    let slug = item.slug.as_deref().unwrap_or_default();
    context! {
        title => item.title.as_str(),
        summary => item.summary.as_str(),
        url => url(format!("/posts/{slug}")),
        published_at => item.published_at.as_deref().unwrap_or_default(),
        reading_minutes => item.reading_minutes,
        tags => item.tags.iter().map(|t| tag_ref(&t.name, &t.slug)).collect::<Vec<_>>(),
    }
}

/// `TagRef` of the contract.
fn tag_ref(name: &str, slug: &str) -> Value {
    context! { name => name, slug => slug, url => tag_url(slug) }
}

/// `TagCount` of the contract.
fn tag_count(name: &str, slug: &str, count: i64) -> Value {
    context! { name => name, slug => slug, url => tag_url(slug), count => count }
}

fn tag_url(slug: &str) -> Value {
    url(format!("/tags/{slug}"))
}

/// Turn a handler result into the response: a missing page renders the
/// theme's 404, other errors the plain error page.
async fn finish(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
    result: Result<Response, AppError>,
) -> Response {
    match result {
        Ok(res) => res,
        Err(AppError::NotFound) => not_found(state, headers, path).await,
        Err(err) => err.into_response(),
    }
}

/// The theme's 404 page (`no-store`, never cached).
async fn not_found(state: &AppState, headers: &HeaderMap, path: &str) -> Response {
    let render = async {
        let req = Request::load(state, headers).await?;
        Ok::<_, AppError>(state.theme.render("404.html", req.ctx(state, path))?)
    };
    match render.await {
        Ok(html) => headers::uncached(StatusCode::NOT_FOUND, html),
        Err(err) => err.into_response(),
    }
}

/// Unknown paths. In single and local mode this router also sees unknown
/// admin, API and preview paths: they get a plain 404, not a themed page
/// with the public headers.
async fn fallback(State(state): State<AppState>, uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    let private = ["/admin", "/api", "/preview"]
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")));
    if private {
        let mut res = AppError::NotFound.into_response();
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        return res;
    }
    not_found(&state, &headers, path).await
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
        for bad in ["a/b", "a b", "x\"><script>", "", "a@b", "é.test"] {
            assert_eq!(base_url(&local, Some(bad)), "http://localhost", "{bad}");
        }
    }

    #[test]
    fn plain_urls_are_not_escaped() {
        assert!(url("/posts/a-b".into()).is_safe());
        assert!(url("http://localhost:8080/".into()).is_safe());
        assert!(!url("/x\"><b>".into()).is_safe());
        assert!(!url("/a b".into()).is_safe());
        assert_eq!(url("/s?q=a&page=2".into()).to_string(), "/s?q=a&amp;page=2");
    }
}
