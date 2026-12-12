//! The admin `Content-Security-Policy`: scripts load only from the admin
//! assets path, never from the whole origin. In `single` and `local` mode
//! the origin also serves the files of HTML posts (`/p/…`), so `'self'`
//! would let markup injected into an admin page load a post's `.js` file.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

use crate::app::{AppState, request_host};
use crate::config::DeployMode;

/// The policy of every admin page that sets no policy of its own.
pub(crate) const DEFAULT_BASE: &str = "default-src 'self'; frame-ancestors 'none'; base-uri 'self'";

/// Where the admin's own scripts are served from.
const ASSETS_PATH: &str = "/admin/assets/";

/// `base` plus a `script-src` limited to the admin assets path of `origin`
/// (`https://admin.example.com`). `base` must not carry a `script-src`.
pub(crate) fn policy(base: &str, origin: &str) -> String {
    debug_assert!(!base.contains("script-src"), "base has its own script-src");
    let base = base.trim_end().trim_end_matches(';');
    format!("{base}; script-src {origin}{ASSETS_PATH}")
}

/// A host that is safe to write into a policy: letters, digits and the
/// characters of `host`, `host:port` and `[v6]:port`.
fn plain_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

/// The origin the admin is served from. `split` and `single` mode know their
/// host (the request was already routed by it) and always use https; `local`
/// mode has no configured host, so it takes the request's own, if plain.
fn origin(state: &AppState, req: &Request) -> Option<String> {
    origin_for(state, request_host(req))
}

/// The admin origin for links written into a page (`https://admin.host`,
/// or locally `http://` and the request's `Host`); `None` when unknown.
pub(crate) fn admin_origin(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    origin_for(state, host)
}

fn origin_for(state: &AppState, request_host: Option<String>) -> Option<String> {
    let cfg = &state.cfg;
    match cfg.mode {
        DeployMode::Split => cfg.admin_host.as_deref().map(|h| format!("https://{h}")),
        DeployMode::Single => cfg.public_host.as_deref().map(|h| format!("https://{h}")),
        DeployMode::Local => request_host
            .filter(|h| plain_host(h))
            .map(|h| format!("http://{}", h.to_ascii_lowercase())),
    }
}

/// Give every admin response its policy: the handler's own (the editor) or
/// the default one, with the script restriction added. When no safe origin
/// can be built, no script may load at all.
pub(crate) async fn apply(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let origin = origin(&state, &req);
    let mut res = next.run(req).await;
    let base = res
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .map_or_else(|| DEFAULT_BASE.to_string(), str::to_string);
    let value = match origin {
        Some(origin) => policy(&base, &origin),
        None => {
            let base = base.trim_end().trim_end_matches(';');
            format!("{base}; script-src 'none'")
        }
    };
    // A value that is not a valid header must never leave the page without
    // the restriction.
    let value = HeaderValue::from_str(&value).unwrap_or_else(|_| {
        HeaderValue::from_static(
            "default-src 'self'; frame-ancestors 'none'; base-uri 'self'; script-src 'none'",
        )
    });
    res.headers_mut()
        .insert(header::CONTENT_SECURITY_POLICY, value);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_the_assets_path_source() {
        assert_eq!(
            policy("default-src 'self'; base-uri 'self'", "https://a.example"),
            "default-src 'self'; base-uri 'self'; script-src https://a.example/admin/assets/"
        );
        assert_eq!(
            policy("default-src 'self';", "http://localhost:8080"),
            "default-src 'self'; script-src http://localhost:8080/admin/assets/"
        );
    }

    #[test]
    fn only_plain_hosts_pass() {
        assert!(plain_host("localhost:8080"));
        assert!(plain_host("[::1]:3000"));
        assert!(!plain_host("a b"));
        assert!(!plain_host("a;script-src *"));
        assert!(!plain_host("a/b"));
        assert!(!plain_host(""));
    }
}
