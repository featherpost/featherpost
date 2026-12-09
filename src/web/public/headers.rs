//! Headers of public HTML pages: the public Content Security Policy,
//! `Cache-Control` and the `ETag` / `If-None-Match` revalidation.

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

/// Public pages run no script. `'unsafe-inline'` styles are needed for the
/// colours and alignment `render::doc` writes into post bodies; embeds may
/// only come from the two video hosts the editor allows.
pub const PUBLIC_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; font-src 'self'; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'";

/// The strong `ETag` of a response body: the first 16 hex characters of its
/// SHA-256, quoted. The page cache stores this next to the body.
pub fn etag(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// True when an `If-None-Match` header lists `etag` (or is `*`). Weak
/// validators (`W/"..."`) match too, as RFC 9110 asks for GET.
fn matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

/// A public page that may be revalidated: `no-cache` plus an `ETag`, and an
/// empty `304` when the request already holds this version.
pub fn page(request: &HeaderMap, html: String) -> Response {
    document(request, "text/html; charset=utf-8", html)
}

/// Like [`page`] for any text document (feed, sitemap, robots.txt).
pub fn document(request: &HeaderMap, content_type: &'static str, body: String) -> Response {
    let tag = etag(body.as_bytes());
    let fresh = matches(request, &tag);
    let mut res = if fresh {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, content_type)], body).into_response()
    };
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if let Ok(value) = HeaderValue::from_str(&tag) {
        headers.insert(header::ETAG, value);
    }
    with_csp(res)
}

/// A public page that must not be stored (404s, search): `no-store`, no
/// `ETag`.
pub fn uncached(status: StatusCode, html: String) -> Response {
    let mut res = (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    with_csp(res)
}

fn with_csp(mut res: Response) -> Response {
    res.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(PUBLIC_CSP),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_is_quoted_sha256_prefix() {
        // SHA-256("") = e3b0c44298fc1c14...
        assert_eq!(etag(b""), "\"e3b0c44298fc1c14\"");
    }

    #[test]
    fn if_none_match_lists_and_weak_tags() {
        let tag = "\"e3b0c44298fc1c14\"";
        let mut headers = HeaderMap::new();
        assert!(!matches(&headers, tag));
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("\"aaaa\", W/\"e3b0c44298fc1c14\""),
        );
        assert!(matches(&headers, tag));
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"bbbb\""));
        assert!(!matches(&headers, tag));
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(matches(&headers, tag));
    }
}
