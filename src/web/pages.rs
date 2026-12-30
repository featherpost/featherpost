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
//!
//! An empty path is the version's entry file, a path ending in `/` that
//! folder's `index.html`. Every response, `404`s and `405`s included,
//! carries the isolation headers: in `split` mode a policy that lets only
//! the public host frame the page, otherwise the CSP sandbox, which gives
//! the page an opaque origin; plus `Referrer-Policy: no-referrer` and
//! `nosniff`. In `split` mode the pages host serves nothing else
//! (`/healthz` answers on every host).
//!
//! The portfolio's files get one more sandbox word, so a tab they open is an
//! ordinary one ([`portfolio_csp`]). Which post that is comes from the
//! database on each request; nothing in a request matters.
//!
//! This file holds the routes, the URLs and the headers; reading and
//! sending a stored file is in `pages_file.rs`.

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::{AppState, request_host};
use crate::config::{Config, DeployMode, Site};
use crate::error::AppError;
use crate::security::preview;
use crate::services::posts::Special;
use crate::services::{self, ServiceError, html_posts};
use crate::web::frame::PLAIN_POPUPS;
use crate::web::pages_file::serve;

/// The resize script, embedded in the binary.
const RESIZE_JS: &str = include_str!("../../assets/pages/resize.js");

/// The path of the resize script below the pages base.
pub(super) const RESIZE_PATH: &str = "/_featherpost/resize.js";

/// The sandbox every pages response gets, in every mode.
const SANDBOX: &str = "sandbox allow-scripts allow-popups allow-forms";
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

/// The `Content-Security-Policy` of every pages response but the
/// portfolio's files ([`portfolio_csp`]). Every mode sandboxes the page (opaque origin, no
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

/// The policy of the portfolio's files: [`isolation_csp`] with
/// [`PLAIN_POPUPS`] added to the sandbox. Only `framed_by` may frame them
/// when it is given (the page's own domain: the policy then does not name
/// the blog), else whoever may frame other pages.
fn portfolio_csp(cfg: &Config, framed_by: Option<&str>) -> HeaderValue {
    let normal = isolation_csp(cfg);
    let policy = match (framed_by, normal.to_str()) {
        (Some(origin), _) => format!("{SANDBOX} {PLAIN_POPUPS}; frame-ancestors {origin}"),
        (None, Ok(policy)) => policy.replacen(SANDBOX, &format!("{SANDBOX} {PLAIN_POPUPS}"), 1),
        // Not reached (the policy is plain ASCII).
        (None, Err(_)) => return normal,
    };
    HeaderValue::from_str(&policy).unwrap_or(normal)
}

/// `res`, a file of the portfolio, with its policy ([`portfolio_csp`]).
fn with_portfolio_policy(cfg: &Config, framed_by: Option<&str>, mut res: Response) -> Response {
    if res.status().is_success() {
        res.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            portfolio_csp(cfg, framed_by),
        );
    }
    res
}

/// The pages routes, rooted at `/`, with the isolation headers on every
/// response and a plain `404` for any other path. In `split` mode they are
/// the whole pages host; otherwise the caller nests them below `/p` with
/// [`Router::nest_service`], so every path below `/p` is theirs and no
/// public page answers there.
pub fn routes(state: &AppState) -> Router<AppState> {
    let router = Router::new()
        .route(RESIZE_PATH, get(resize_js))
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
        // Only the portfolio's files have a policy of their own; every other response,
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

/// `GET {base}/_featherpost/resize.js`, cached for a day.
async fn resize_js() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/javascript"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        RESIZE_JS,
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
    req: Request,
) -> Response {
    let Ok(Path((post_id, version))) = params else {
        return not_found();
    };
    let own_host = on_portfolio_host(&state.cfg, &req);
    public(&state, own_host, &post_id, &version, "").await
}

async fn public_file(
    State(state): State<AppState>,
    params: Result<Path<(String, String, String)>, PathRejection>,
    req: Request,
) -> Response {
    // A path that does not decode to UTF-8 names no stored file.
    let Ok(Path((post_id, version, path))) = params else {
        return not_found();
    };
    let own_host = on_portfolio_host(&state.cfg, &req);
    public(&state, own_host, &post_id, &version, &path).await
}

/// Whether `req` came to the portfolio's own domain.
fn on_portfolio_host(cfg: &Config, req: &Request) -> bool {
    cfg.classify(request_host(req).as_deref()) == Site::Portfolio
}

/// Serve `path` of a published post's current version; `own_host` says the
/// request came to the portfolio's domain.
async fn public(
    state: &AppState,
    own_host: bool,
    post_id: &str,
    version: &str,
    path: &str,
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
    let portfolio = found.special == Some(Special::Portfolio);
    let served = match state.cfg.mode {
        DeployMode::Split => !portfolio || state.cfg.portfolio_host.is_some(),
        // The portfolio's files only where its page is, and no others on a
        // domain of its own.
        _ => state.cfg.portfolio_on_blog() || portfolio == own_host,
    };
    if !served {
        return not_found();
    }
    let res = serve(state, &found.version, path, PUBLISHED).await;
    if portfolio {
        let framed_by = state.cfg.portfolio_origin();
        let framed_by = framed_by.filter(|_| state.cfg.mode == DeployMode::Split);
        return with_portfolio_policy(&state.cfg, framed_by.as_deref(), res);
    }
    res
}

async fn preview_entry(
    State(state): State<AppState>,
    params: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path(token)) = params else {
        return not_found();
    };
    let own_host = on_portfolio_host(&state.cfg, &req);
    preview(&state, own_host, &token, "").await
}

async fn preview_file(
    State(state): State<AppState>,
    params: Result<Path<(String, String)>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path((token, path))) = params else {
        return not_found();
    };
    let own_host = on_portfolio_host(&state.cfg, &req);
    preview(&state, own_host, &token, &path).await
}

/// Serve `path` of the version a valid page token names, unless the post
/// is in the trash. Never stored: the token is in the URL.
async fn preview(state: &AppState, own_host: bool, token: &str, path: &str) -> Response {
    if own_host {
        return not_found();
    }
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
    let special = services::posts::check_preview_link(&state.db, token.post_id).await?;
    let found = html_posts::find_version(&state.db, token.post_id, token.version)
        .await?
        .ok_or(ServiceError::NotFound)?;
    let res = serve(state, &found, path, "no-store").await;
    // The blog and the admin show previews.
    Ok(match special {
        Some(Special::Portfolio) => with_portfolio_policy(&state.cfg, None, res),
        _ => res,
    })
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
    fn the_portfolio_policy_adds_plain_popups_and_nothing_else() {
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
            let mut portfolio = words(portfolio_csp(&cfg, None));
            let added = portfolio.iter().position(|word| word == PLAIN_POPUPS);
            portfolio.remove(added.unwrap());
            assert_eq!(portfolio, words(isolation_csp(&cfg)));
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
