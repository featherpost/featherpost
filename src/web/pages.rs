//! The files of HTML posts, served from the pages origin (docs/security.md §1):
//! the pages host in `split` mode, `/p/` on the one host in `single` and
//! `local` mode.
//!
//! - `GET {base}/{post_id}/v{n}/{*path}`: the current version of a
//!   published post that is not in the trash, cached for 5 minutes (a
//!   version never changes, but it can stop being public); anything else
//!   is a plain `404`.
//! - `GET {base}/t/{token}/{*path}`: any version of a post that is not in
//!   the trash, behind a signed page preview token (`no-store`).
//! - `GET {base}/_featherpost/resize.js`: the script added to every served
//!   `.html` / `.htm` page; it reports the page height to the embedding page.
//! - `GET {base}/_featherpost/print.js`: the script that opens the print
//!   dialog, added only to the About page's print version.
//!
//! An empty path is the version's entry file, a path ending in `/` that
//! folder's `index.html`. Every response, `404`s and `405`s included,
//! carries the isolation headers: in `split` mode a policy that lets only
//! the public host frame the page, otherwise the CSP sandbox, which gives
//! the page an opaque origin; plus `Referrer-Policy: no-referrer` and
//! `nosniff`. In `split` mode the pages host serves nothing else
//! (`/healthz` answers on every host).
//!
//! One response gets a wider sandbox: the entry file of the published About
//! page, asked for with exactly `?print=1`, may also open dialogs
//! ([`print_csp`]), since printing is one. Which page that is comes from
//! the database on each request; nothing else in a request matters.
//!
//! This file holds the routes, the URLs and the headers; reading and
//! sending a stored file is in `pages_file.rs`.

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::config::{Config, DeployMode};
use crate::error::AppError;
use crate::render::xml::escape_attr;
use crate::security::preview;
use crate::services::html_posts::HtmlView;
use crate::services::{self, ServiceError, html_posts};
use crate::web::pages_file::{is_entry, serve, serve_print};
use fp_theme::SiteLanguage;

/// The resize script, embedded in the binary.
const RESIZE_JS: &str = include_str!("../../assets/pages/resize.js");

/// The path of the resize script below the pages base.
pub(super) const RESIZE_PATH: &str = "/_featherpost/resize.js";

/// The print script, embedded in the binary: served here for an HTML page,
/// and inline in the print page built from Markdown.
pub(crate) const PRINT_JS: &str = include_str!("../../assets/pages/print.js");

/// The path of the print script below the pages base.
pub(super) const PRINT_PATH: &str = "/_featherpost/print.js";

/// The query that asks for the print version of the About page.
const PRINT_QUERY: &str = "print=1";

/// The print button and the line beside it: English, Vietnamese.
const PRINT_TEXTS: [(&str, &str); 2] = [
    (
        "Print",
        "If the print dialog does not open, open this page in Chrome or Safari and choose Print.",
    ),
    (
        "In",
        "Nếu hộp thoại in không hiện, hãy mở trang này bằng Chrome hoặc Safari rồi chọn In.",
    ),
];

/// The sandbox every pages response gets, in every mode.
const SANDBOX: &str = "sandbox allow-scripts allow-popups allow-forms";
/// The sandbox of the one response that may open the print dialog.
const PRINT_SANDBOX: &str = "sandbox allow-scripts allow-popups allow-forms allow-modals";

/// The policy of every pages response in `single` and `local` mode (from
/// the theme library).
pub(crate) use fp_theme::csp::SANDBOX_CSP;

/// A version's files never change (a new upload is a new `v{n}`), but the
/// post can be unpublished, trashed or purged, or roll back to another
/// version: browsers and CDNs keep a file at most 5 minutes after that.
const PUBLISHED: &str = "public, max-age=300";

/// The path prefix of the pages routes: none on the pages host (`split`),
/// `/p` on the one host otherwise.
pub const fn base_path(mode: DeployMode) -> &'static str {
    match mode {
        DeployMode::Split => "",
        DeployMode::Single | DeployMode::Local => "/p",
    }
}

/// Where page URLs start: `https://{PAGES_HOST}` in `split` mode, `/p`
/// otherwise.
fn origin(cfg: &Config) -> String {
    cfg.pages_origin()
        .unwrap_or_else(|| base_path(cfg.mode).to_string())
}

/// The public URL of file `entry` of version `version` of post `post_id`:
/// `https://{PAGES_HOST}/{post_id}/v{version}/{entry}` in `split` mode,
/// `/p/{post_id}/v{version}/{entry}` otherwise. It answers only while the
/// post is published and this version is its current one.
pub fn page_url(cfg: &Config, post_id: i64, version: i64, entry: &str) -> String {
    format!(
        "{}/{post_id}/v{version}/{}",
        origin(cfg),
        encode_path(entry)
    )
}

/// The public URL of the print version of the About page shown by `view`:
/// its entry page, which then opens the print dialog.
pub fn print_url(cfg: &Config, view: &HtmlView) -> String {
    let page = page_url(cfg, view.post_id, view.version, &view.entry);
    format!("{page}?{PRINT_QUERY}")
}

/// The attributes [`PRINT_JS`] reads from its own tag: the texts of its
/// bar in the site language.
pub(crate) fn print_attributes(language: SiteLanguage) -> String {
    let [en, vi] = PRINT_TEXTS;
    let (button, hint) = match language {
        SiteLanguage::En => en,
        SiteLanguage::Vi => vi,
    };
    format!(
        "data-print=\"{}\" data-hint=\"{}\"",
        escape_attr(button),
        escape_attr(hint)
    )
}

/// A preview URL of file `entry` of version `version` of post `post_id`,
/// valid for 30 minutes whatever the post's status (not in the trash):
/// `https://{PAGES_HOST}/t/{token}/{entry}` in `split` mode,
/// `/p/t/{token}/{entry}` otherwise.
pub fn preview_page_url(state: &AppState, post_id: i64, version: i64, entry: &str) -> String {
    let expires_at = jiff::Timestamp::now().as_second() + preview::PREVIEW_TTL_SECS;
    let token = preview::sign_page(&state.preview_key, post_id, version, expires_at);
    format!("{}/t/{token}/{}", origin(&state.cfg), encode_path(entry))
}

/// Percent-encode a stored file path for a URL: unreserved characters and
/// `/` stay, every other byte is `%XX`.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The `Content-Security-Policy` of every pages response but one
/// ([`print_csp`]). Every mode sandboxes the page (opaque origin, no
/// storage or cookies), so a page opened on its own on the pages host
/// shares nothing with other pages.
fn isolation_csp(cfg: &Config) -> HeaderValue {
    match (cfg.mode, cfg.public_host.as_deref()) {
        (DeployMode::Split, Some(public)) => {
            HeaderValue::from_str(&format!("{SANDBOX}; frame-ancestors https://{public}"))
                // A host from the configuration is plain ASCII.
                .unwrap_or_else(|_| {
                    HeaderValue::from_static(
                        "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'",
                    )
                })
        }
        _ => HeaderValue::from_static(SANDBOX_CSP),
    }
}

/// The policy of the About page's print version: [`isolation_csp`] with
/// `allow-modals` added to the sandbox and nothing else changed.
pub(super) fn print_csp(cfg: &Config) -> HeaderValue {
    let normal = isolation_csp(cfg);
    normal
        .to_str()
        .ok()
        .map(|policy| policy.replacen(SANDBOX, PRINT_SANDBOX, 1))
        .and_then(|policy| HeaderValue::from_str(&policy).ok())
        // Not reached (the policy is plain ASCII); no dialogs if it were.
        .unwrap_or(normal)
}

/// The pages routes, rooted at `/`, with the isolation headers on every
/// response and a plain `404` for any other path. In `split` mode they are
/// the whole pages host; otherwise the caller nests them below `/p` with
/// [`Router::nest_service`], so every path below `/p` is theirs and no
/// public page answers there.
pub fn routes(state: &AppState) -> Router<AppState> {
    let router = Router::new()
        .route(RESIZE_PATH, get(resize_js))
        .route(PRINT_PATH, get(print_js))
        .route("/{post_id}/{version}/", get(public_entry))
        .route("/{post_id}/{version}/{*path}", get(public_file))
        .route("/t/{token}/", get(preview_entry))
        .route("/t/{token}/{*path}", get(preview_file))
        .fallback(not_found_handler);
    router
        // A handler's own `Cache-Control` wins; everything else, `404`s and
        // `405`s included, must not be stored.
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        // Only `serve_print` sets a policy of its own; every other response,
        // errors included, has none and gets this one.
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            isolation_csp(&state.cfg),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        // The sandbox gives a page an opaque origin (`null`), so its own
        // `fetch`, fonts and module scripts are cross-origin requests to
        // these routes. Everything here is public (a published post) or
        // reached through a signed preview token, and no cookie is ever
        // sent or read, so any origin may read it.
        .layer(SetResponseHeaderLayer::overriding(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        ))
}

/// `GET {base}/_featherpost/resize.js`.
async fn resize_js() -> Response {
    script(RESIZE_JS)
}

/// `GET {base}/_featherpost/print.js`.
async fn print_js() -> Response {
    script(PRINT_JS)
}

/// One of the app's own scripts, cached for a day.
fn script(source: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/javascript"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        source,
    )
        .into_response()
}

async fn not_found_handler() -> Response {
    not_found()
}

/// The plain `404` of the pages routes (the layer adds the isolation headers).
pub(super) fn not_found() -> Response {
    let mut res = AppError::NotFound.into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn public_entry(
    State(state): State<AppState>,
    params: Result<Path<(String, String)>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Response {
    let Ok(Path((post_id, version))) = params else {
        return not_found();
    };
    public(&state, &post_id, &version, "", query.as_deref()).await
}

async fn public_file(
    State(state): State<AppState>,
    params: Result<Path<(String, String, String)>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Response {
    // A path that does not decode to UTF-8 names no stored file.
    let Ok(Path((post_id, version, path))) = params else {
        return not_found();
    };
    public(&state, &post_id, &version, &path, query.as_deref()).await
}

/// Serve `path` of a published post's current version. The About page's
/// entry file becomes its print version when the query asks for it; any
/// other query changes nothing.
async fn public(
    state: &AppState,
    post_id: &str,
    version: &str,
    path: &str,
    query: Option<&str>,
) -> Response {
    let (Some(post_id), Some(version)) = (
        parse_number(post_id),
        version.strip_prefix('v').and_then(parse_number),
    ) else {
        return not_found();
    };
    let found = match html_posts::public_version(&state.db, post_id, version).await {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(err) => return AppError::from(err).into_response(),
    };
    let print =
        found.is_about && query == Some(PRINT_QUERY) && is_entry(path, &found.version.entry);
    if !print {
        return serve(state, &found.version, path, PUBLISHED).await;
    }
    match services::settings::site(&state.db).await {
        Ok(site) => serve_print(state, &found.version, site.language).await,
        Err(err) => AppError::from(err).into_response(),
    }
}

async fn preview_entry(
    State(state): State<AppState>,
    params: Result<Path<String>, PathRejection>,
) -> Response {
    let Ok(Path(token)) = params else {
        return not_found();
    };
    preview(&state, &token, "").await
}

async fn preview_file(
    State(state): State<AppState>,
    params: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Ok(Path((token, path))) = params else {
        return not_found();
    };
    preview(&state, &token, &path).await
}

/// Serve `path` of the version a valid page token names, unless the post
/// is in the trash. Never stored: the token is in the URL.
async fn preview(state: &AppState, token: &str, path: &str) -> Response {
    let mut res = match previewed(state, token, path).await {
        Ok(res) => res,
        Err(ServiceError::NotFound) => not_found(),
        Err(err) => AppError::from(err).into_response(),
    };
    res.headers_mut().insert(
        HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, nofollow"),
    );
    res
}

async fn previewed(state: &AppState, token: &str, path: &str) -> Result<Response, ServiceError> {
    let now = jiff::Timestamp::now().as_second();
    let token =
        preview::verify_page(&state.preview_key, token, now).ok_or(ServiceError::NotFound)?;
    services::posts::check_preview_link(&state.db, token.post_id).await?;
    let found = html_posts::find_version(&state.db, token.post_id, token.version)
        .await?
        .ok_or(ServiceError::NotFound)?;
    Ok(serve(state, &found, path, "no-store").await)
}

/// A positive number written without sign or leading zero.
fn parse_number(text: &str) -> Option<i64> {
    let value: i64 = text.parse().ok()?;
    (value > 0 && value.to_string() == text).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_canonical() {
        assert_eq!(parse_number("12"), Some(12));
        for bad in ["0", "012", "+1", "-1", "", "1a", "99999999999999999999"] {
            assert_eq!(parse_number(bad), None, "{bad}");
        }
    }

    #[test]
    fn paths_are_encoded() {
        assert_eq!(encode_path("index.html"), "index.html");
        assert_eq!(encode_path("my page.htm"), "my%20page.htm");
        assert_eq!(encode_path("a/b?#%.html"), "a/b%3F%23%25.html");
        assert_eq!(encode_path("é.html"), "%C3%A9.html");
    }

    #[test]
    fn the_print_policy_adds_dialogs_and_nothing_else() {
        let split = [
            ("DEPLOY_MODE", "split"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("ADMIN_HOST", "admin.example.com"),
            ("PAGES_HOST", "pages.example.com"),
            ("SESSION_SECRET", &"ab".repeat(32)),
        ];
        let single = [
            ("DEPLOY_MODE", "single"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("SESSION_SECRET", &"ab".repeat(32)),
        ];
        for vars in [&split[..], &single[..], &[]] {
            let lookup = |key: &str| {
                let found = vars.iter().find(|(name, _)| *name == key);
                found.map(|(_, value)| value.to_string())
            };
            let cfg = Config::from_lookup(lookup).unwrap();
            let words = |policy: HeaderValue| -> Vec<String> {
                let policy = policy.to_str().unwrap().replace(';', " ;");
                policy.split(' ').map(str::to_string).collect()
            };
            let mut print = words(print_csp(&cfg));
            let added = print.iter().position(|word| word == "allow-modals");
            print.remove(added.unwrap());
            assert_eq!(print, words(isolation_csp(&cfg)));
        }
    }

    #[test]
    fn the_resize_script_posts_its_height() {
        assert!(RESIZE_JS.contains("featherpost: \"height\""));
        assert!(RESIZE_JS.contains("\"*\""));
        // Behaviour is tested in web/test/page_resize.test.mjs.
        assert!(RESIZE_JS.contains("getBoundingClientRect().height"));
    }
}
