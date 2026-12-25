//! The public page cache: which GETs are stored and under which key.

use axum::extract::{Request as HttpRequest, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

use super::{base_url, color_scheme, headers, theme_preview};
use crate::app::AppState;
use crate::config::{Config, DeployMode};
use crate::page_cache::CachedPage;
use fp_theme::color_scheme::ColorScheme;

/// Serve a GET from the page cache, or render it and keep the result when
/// it is a `200` built by [`headers::document`]. None of these routes reads
/// the query string, so the key leaves it out. Percent-encoded paths are
/// passed through uncached: every slug is plain ASCII, so they would only
/// add other keys for the same page. A theme preview neither reads nor
/// writes the cache.
pub(super) async fn page_cache(
    State(state): State<AppState>,
    req: HttpRequest,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if req.method() != Method::GET || path.contains('%') || theme_preview::current().is_some() {
        return next.run(req).await;
    }
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    let scheme = color_scheme::chosen(req.headers());
    let key = cache_key(&state.cfg, host, path, scheme);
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
        view: document.view,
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
/// it rejects maps to the same key as its fallback. A page rendered for a
/// reader's choice of light or dark adds `#light` or `#dark`, which no path
/// can hold.
fn cache_key(cfg: &Config, host: Option<&str>, path: &str, scheme: Option<ColorScheme>) -> String {
    let base = base_url(cfg, host);
    let host = base.split_once("://").map_or(base.as_str(), |(_, h)| h);
    match scheme {
        Some(scheme) => format!("{host}:{path}#{}", scheme.code()),
        None => format!("{host}:{path}"),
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
    fn cache_key_uses_the_base_url_host() {
        let local = config(&[]);
        assert_eq!(
            cache_key(&local, Some("Blog.Local:8080"), "/", None),
            "blog.local:8080:/"
        );
        assert_eq!(
            cache_key(&local, Some("a b"), "/tags", None),
            "localhost:/tags"
        );
        assert_eq!(cache_key(&local, None, "/tags", None), "localhost:/tags");
        let single = config(&[
            ("DEPLOY_MODE", "single"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("SESSION_SECRET", &"ab".repeat(32)),
        ]);
        assert_eq!(
            cache_key(&single, Some("other.test"), "/feed.xml", None),
            "blog.example.com:/feed.xml"
        );
        assert_eq!(
            cache_key(&single, None, "/tags", Some(ColorScheme::Dark)),
            "blog.example.com:/tags#dark"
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
}
