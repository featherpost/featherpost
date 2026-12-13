//! Public blog routes, rendered through the theme (docs/themes.md).

mod assets;
mod feeds;
pub(crate) mod headers;
mod home;
mod posts;
mod search;
mod tags;
pub(crate) mod theme_preview;

pub(crate) use posts::{Framed, render_preview};

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request as HttpRequest, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use minijinja::value::Serde;
use minijinja::{Value, context};

use crate::app::AppState;
use crate::config::{Config, DeployMode};
use crate::error::AppError;
use crate::page_cache::CachedPage;
use crate::render::fonts::{self, FontChoice};
use crate::services;
use crate::services::media_html::Cover;
use crate::services::posts::PostListItem;
use crate::services::settings::Site;
use crate::services::site_images::Branding;
use fp_theme::{Theme, ThemeSource};

/// Every public route. Unknown paths get the theme's 404 page.
/// Pages, tags and feeds go through the page cache; search (it depends on
/// the query), assets (already in memory) and 404s do not. A theme preview
/// cookie switches the theme for its browser ([`theme_preview`]).
pub fn routes(state: &AppState) -> Router<AppState> {
    let cached = Router::new()
        .merge(home::routes())
        .merge(posts::routes())
        .merge(tags::routes())
        .merge(feeds::routes())
        .route_layer(from_fn_with_state(state.clone(), page_cache));
    Router::new()
        .merge(cached)
        .merge(search::routes())
        .merge(assets::routes())
        .merge(crate::web::site_images::routes())
        .merge(crate::web::fonts::routes())
        .fallback(fallback)
        .layer(from_fn_with_state(state.clone(), theme_preview::layer))
}

/// Serve a GET from the page cache, or render it and keep the result when
/// it is a `200` built by [`headers::document`]. None of these routes reads
/// the query string, so the key leaves it out. Percent-encoded paths are
/// passed through uncached: every slug is plain ASCII, so they would only
/// add other keys for the same page. A theme preview neither reads nor
/// writes the cache.
async fn page_cache(State(state): State<AppState>, req: HttpRequest, next: Next) -> Response {
    let path = req.uri().path();
    if req.method() != Method::GET || path.contains('%') || theme_preview::current().is_some() {
        return next.run(req).await;
    }
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    let key = cache_key(&state.cfg, host, path);
    if let Some(page) = state.pages.get(&key) {
        return headers::cached(req.headers(), &page);
    }
    // Local mode answers any Host; only the host names the operator can mean
    // are worth a cache slot, or distinct Host headers would fill the cap.
    let cacheable = cacheable_host(&state.cfg, host);

    let generation = state.pages.generation();
    let (mut parts, body) = req.into_parts();
    let request_headers = parts.headers.clone();
    // The handler must return the full body, even to a revalidation.
    parts.headers.remove(header::IF_NONE_MATCH);
    let res = next.run(HttpRequest::from_parts(parts, body)).await;
    let Some(document) = res.extensions().get::<headers::Document>().cloned() else {
        return res;
    };
    if res.status() != StatusCode::OK {
        return res;
    }
    let Ok(body) = axum::body::to_bytes(res.into_body(), usize::MAX).await else {
        return headers::internal_error();
    };
    let page = CachedPage {
        status: StatusCode::OK.as_u16(),
        content_type: document.content_type,
        body,
        etag: document.etag,
        csp: document.csp,
    };
    let res = headers::cached(&request_headers, &page);
    if cacheable {
        state.pages.insert_since(generation, key, page);
    }
    res
}

/// Whether a page for this Host may be stored. Split and single mode key on
/// the configured public host, so one entry per page. In local mode the raw
/// Host must be exactly one canonical form (`localhost`, `127.0.0.1`, `[::1]`
/// or a configured host), with no port or with the server's own listening
/// port written without leading zeros; any other spelling is served but not
/// stored, because the cache key carries the Host as sent.
fn cacheable_host(cfg: &Config, host: Option<&str>) -> bool {
    if cfg.mode != DeployMode::Local {
        return true;
    }
    let Some(host) = host else { return false };
    let host = host.trim().to_ascii_lowercase();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !host.ends_with(']') => {
            if port != cfg.bind_addr.port().to_string() {
                return false;
            }
            name
        }
        _ => host.as_str(),
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
        || [&cfg.public_host, &cfg.admin_host, &cfg.pages_host]
            .into_iter()
            .flatten()
            .any(|configured| configured == name)
}

/// `"{host}:{path}"`, with the host as [`base_url`] uses it: a Host header
/// it rejects maps to the same key as its fallback.
fn cache_key(cfg: &Config, host: Option<&str>, path: &str) -> String {
    let base = base_url(cfg, host);
    let host = base.split_once("://").map_or(base.as_str(), |(_, h)| h);
    format!("{host}:{path}")
}

/// The menu section a path belongs to, for marking the current menu item:
/// `posts` (the post list, its pages and single posts), `tags`, `search`,
/// or `home` for the front page.
pub fn section(path: &str) -> &'static str {
    if path == "/posts" || path.starts_with("/posts/") || path.starts_with("/page/") {
        "posts"
    } else if path == "/tags" || path.starts_with("/tags/") {
        "tags"
    } else if path == "/search" {
        "search"
    } else {
        "home"
    }
}

/// The context every theme template receives (`site`, `nav`, `section`,
/// `canonical`, `theme_name`, `year`, `options`); page handlers add their
/// own variables to it. `saved_options` are the saved options of `theme`'s
/// name (`null` for none).
pub fn base_ctx(
    theme: &Theme,
    saved_options: &serde_json::Value,
    site: &Site,
    branding: &Branding,
    fonts: &FontChoice,
    base_url: &str,
    path: &str,
) -> Value {
    let year = site.timezone.to_datetime(jiff::Timestamp::now()).year();
    context! {
        site => context! {
            title => site.title.as_str(),
            description => site.description.as_str(),
            language => site.language.code(),
            timezone_name => site.timezone_name.as_str(),
            base_url => url(base_url.to_string()),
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
        },
        nav => context! {
            home => url("/".to_string()),
            posts => url("/posts".to_string()),
            tags => url("/tags".to_string()),
            search => url("/search".to_string()),
            feed => url("/feed.xml".to_string()),
        },
        section => section(path.split('?').next().unwrap_or(path)),
        canonical => url(format!("{base_url}{path}")),
        theme_name => theme.name(),
        year => year,
        options => Value::from(Serde(theme.resolve_options(saved_options))),
    }
}

/// Uploaded themes rendering at once. A theme is untrusted: its template
/// can be slow or build huge strings within the fuel limit, so uploaded
/// themes render on blocking threads, two at a time, never on the async
/// workers that also serve the admin.
static THEME_RENDERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
/// How long a page waits for a render slot.
const THEME_RENDER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How long an uploaded theme may take for one page. A slower render keeps
/// its slot until it ends (a thread cannot be stopped), but the visitor
/// gets the built-in theme's page meanwhile.
const THEME_RENDER_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Render `template` with the request's theme. When an uploaded theme
/// fails on a real page (it passed the sample renders, so real data must
/// differ), takes too long, or every render slot is taken, the failure is
/// logged once per theme and template and the same template is rendered
/// with the built-in theme and its default options: saved options belong
/// to the other theme. Built-in failures are errors.
async fn render(
    state: &AppState,
    req: &Request,
    template: &str,
    ctx: Value,
) -> Result<String, AppError> {
    let theme = &req.theme;
    if theme.source() != ThemeSource::Uploaded {
        return Ok(with_fonts(req, theme.render(template, ctx)?));
    }
    let err = match render_uploaded(theme.clone(), template, ctx.clone()).await {
        Ok(html) => return Ok(with_fonts(req, html)),
        Err(err) => err,
    };
    let key = theme.key();
    if state.first_theme_failure(&key, template) {
        tracing::error!(
            theme = %key,
            template,
            error = %format!("{err:#}"),
            "theme template failed on a real page; rendering it with the built-in theme"
        );
        // Nobody reads the log: tell the administrators, off this request.
        let (state, theme_name, template) = (state.clone(), key.clone(), template.to_string());
        tokio::spawn(async move {
            let params = serde_json::json!({ "theme": theme_name, "template": template });
            let raised = crate::services::notifications::raise_system(
                &state.notify_parts(),
                crate::services::notifications::THEME_FAILED_KIND,
                crate::services::notifications::Severity::Warning,
                &params,
                false,
            )
            .await;
            if let Err(err) = raised {
                tracing::warn!(error = %format!("{err:#}"), "cannot record the theme failure");
            }
        });
    }
    let builtin = &state.builtin_theme;
    let ctx = context! {
        theme_name => builtin.name(),
        options => Value::from(Serde(builtin.resolve_options(&serde_json::Value::Null))),
        ..ctx
    };
    Ok(with_fonts(req, builtin.render(template, ctx)?))
}

/// Render with an uploaded theme on a blocking thread, within
/// [`THEME_RENDERS`] and [`THEME_RENDER_LIMIT`].
async fn render_uploaded(theme: Arc<Theme>, template: &str, ctx: Value) -> anyhow::Result<String> {
    let template = template.to_string();
    let limits = (THEME_RENDER_WAIT, THEME_RENDER_LIMIT);
    render_off_worker(&THEME_RENDERS, limits, move || theme.render(&template, ctx)).await
}

/// Run `render` on a blocking thread holding a permit of `slots`: an error
/// when no permit comes within `wait` or the render takes longer than
/// `limit` (the thread keeps its permit until the render ends).
async fn render_off_worker<F>(
    slots: &'static tokio::sync::Semaphore,
    (wait, limit): (std::time::Duration, std::time::Duration),
    render: F,
) -> anyhow::Result<String>
where
    F: FnOnce() -> Result<String, fp_theme::ThemeError> + Send + 'static,
{
    let permit = match tokio::time::timeout(wait, slots.acquire()).await {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) | Err(_) => anyhow::bail!("every theme render slot is busy"),
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        render()
    });
    match tokio::time::timeout(limit, task).await {
        Ok(Ok(result)) => Ok(result?),
        Ok(Err(join)) => Err(anyhow::anyhow!("the render panicked: {join}")),
        Err(_) => anyhow::bail!("the render took longer than {limit:?}"),
    }
}

/// Add the blog's font links before the page's `</head>`.
fn with_fonts(req: &Request, html: String) -> String {
    let links = fonts::head_links(&req.fonts, req.site.language);
    fonts::inject_head(&html, &links)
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
/// when it starts with a letter, a digit or `[` and holds nothing but
/// letters, digits and `. : - [ ]`; otherwise the base is `http://localhost`.
pub(crate) fn base_url(cfg: &Config, host: Option<&str>) -> String {
    match (cfg.mode, cfg.public_host.as_deref()) {
        (DeployMode::Split | DeployMode::Single, Some(public)) => format!("https://{public}"),
        _ => {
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
struct Request {
    site: Site,
    branding: Branding,
    fonts: FontChoice,
    base: String,
    theme: Arc<Theme>,
    /// The saved options of `theme`'s name.
    options: serde_json::Value,
}

impl Request {
    async fn load(state: &AppState, headers: &HeaderMap) -> Result<Self, AppError> {
        let site = services::settings::site(&state.db).await?;
        let branding = services::site_images::branding(&state.db).await?;
        let fonts = services::fonts::choice(&state.db).await?;
        let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
        let base = base_url(&state.cfg, host);
        let theme = theme_preview::current().unwrap_or_else(|| state.theme());
        let options = services::themes::saved_options(&state.db.read, theme.name()).await?;
        Ok(Self {
            site,
            branding,
            fonts,
            base,
            theme,
            options,
        })
    }

    /// [`base_ctx`] for the page at `path`.
    fn ctx(&self, path: &str) -> Value {
        base_ctx(
            &self.theme,
            &self.options,
            &self.site,
            &self.branding,
            &self.fonts,
            &self.base,
            path,
        )
    }

    /// Render `template` with this request's theme (see [`render`]).
    async fn render(
        &self,
        state: &AppState,
        template: &str,
        ctx: Value,
    ) -> Result<String, AppError> {
        render(state, self, template, ctx).await
    }
}

/// `Cover` of the contract: `{ url, width, height, alt, srcset,
/// share_url }`. `srcset` is empty when the image has no variants;
/// `share_url` is absolute (on `base`), for `og:image`.
fn cover_value(cover: &Cover, base: &str) -> Value {
    context! {
        url => url(cover.url()),
        width => cover.img.width,
        height => cover.img.height,
        alt => cover.alt.as_str(),
        // Built from a checked media path: digits, letters, `/ - . , ` only.
        srcset => Value::from_safe_string(cover.srcset()),
        share_url => url(format!("{base}{}", cover.share_url())),
    }
}

/// A post in a list (`PostItem` of the contract). An HTML post without a
/// summary shows the excerpt of its current version instead. `base` is
/// the blog's absolute URL (for the cover's `share_url`).
fn post_item(cfg: &Config, base: &str, item: &PostListItem) -> Value {
    let slug = item.slug.as_deref().unwrap_or_default();
    let html = match (&item.html_version, &item.html_entry) {
        (Some(version), Some(entry)) if item.kind == "html" => {
            html_ref(cfg, item.id, *version, entry, &item.display_mode)
        }
        _ => Value::from(()),
    };
    context! {
        title => item.title.as_str(),
        summary => item.summary_or_excerpt(),
        url => url(format!("/posts/{slug}")),
        published_at => item.published_at.as_deref().unwrap_or_default(),
        reading_minutes => item.reading_minutes,
        tags => item.tags.iter().map(|t| tag_ref(&t.name, &t.slug)).collect::<Vec<_>>(),
        kind => item.kind.as_str(),
        html => html,
        cover => item
            .cover_json
            .as_deref()
            .and_then(Cover::from_json)
            .map(|cover| cover_value(&cover, base)),
    }
}

/// `post.html` / `PostItem.html` of the contract: `{ url, mode }`, the
/// public URL of the current version's entry page and the display mode.
fn html_ref(cfg: &Config, post_id: i64, version: i64, entry: &str, mode: &str) -> Value {
    context! {
        url => url(crate::web::pages::page_url(cfg, post_id, version, entry)),
        mode => mode,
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
        req.render(state, "404.html", req.ctx(path)).await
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
        return headers::plain_not_found();
    }
    not_found(&state, &headers, path).await
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn theme_renders_wait_for_a_slot_and_time_out() {
        use std::time::Duration;
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        // Generous limits where the render must succeed (a loaded test
        // machine), short ones where it must give up.
        let roomy = (Duration::from_secs(5), Duration::from_secs(5));
        let quick = (Duration::from_millis(50), Duration::from_millis(50));
        let ok = render_off_worker(&SLOTS, roomy, || Ok("page".to_string())).await;
        assert_eq!(ok.unwrap(), "page");

        // Too slow: the page gives up, the slot stays taken until it ends.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let slow = render_off_worker(&SLOTS, quick, move || {
            let _ = wait.recv();
            Ok("late".to_string())
        });
        let err = slow.await.unwrap_err().to_string();
        assert!(err.contains("took longer"), "{err}");
        let busy = render_off_worker(&SLOTS, quick, || Ok("page".to_string())).await;
        assert!(busy.unwrap_err().to_string().contains("busy"));

        release.send(()).unwrap();
        let ok = render_off_worker(&SLOTS, roomy, || Ok("page".to_string())).await;
        assert_eq!(ok.unwrap(), "page");
    }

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

    #[test]
    fn cache_key_uses_the_base_url_host() {
        let local = config(&[]);
        assert_eq!(
            cache_key(&local, Some("Blog.Local:8080"), "/"),
            "blog.local:8080:/"
        );
        assert_eq!(cache_key(&local, Some("a b"), "/tags"), "localhost:/tags");
        assert_eq!(cache_key(&local, None, "/tags"), "localhost:/tags");
        let single = config(&[
            ("DEPLOY_MODE", "single"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("SESSION_SECRET", &"ab".repeat(32)),
        ]);
        assert_eq!(
            cache_key(&single, Some("other.test"), "/feed.xml"),
            "blog.example.com:/feed.xml"
        );
    }

    #[test]
    fn local_mode_stores_only_known_hosts() {
        let local = config(&[("BIND_ADDR", "0.0.0.0:8080")]);
        for host in [
            "localhost",
            "LOCALHOST:8080",
            "127.0.0.1:8080",
            "127.0.0.1",
            "[::1]:8080",
            "[::1]",
        ] {
            assert!(cacheable_host(&local, Some(host)), "{host}");
        }
        for host in [
            "evil.example",
            "192.168.1.5:80",
            "x.localhost",
            "localhost:1",
            "localhost:00080",
            "localhost:3000",
            "localhost.",
            "localhost.:8080",
            "127.0.0.1:1",
            "[::1]:1",
            "localhost:",
        ] {
            assert!(!cacheable_host(&local, Some(host)), "{host}");
        }
        assert!(!cacheable_host(&local, None));
        let configured = config(&[("PUBLIC_HOST", "blog.test")]);
        assert!(cacheable_host(&configured, Some("blog.test")));
        assert!(cacheable_host(&configured, Some("blog.test:3000")));
        assert!(!cacheable_host(&configured, Some("blog.test:9")));
        assert!(!cacheable_host(&configured, Some("blog.test.")));
        let single = config(&[
            ("DEPLOY_MODE", "single"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("SESSION_SECRET", &"ab".repeat(32)),
        ]);
        assert!(cacheable_host(&single, Some("other.test")));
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
