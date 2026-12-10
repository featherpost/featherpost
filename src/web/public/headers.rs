//! Headers of public HTML pages: the public Content Security Policy,
//! `Cache-Control` and the `ETag` / `If-None-Match` revalidation.

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::error::AppError;
use crate::page_cache::CachedPage;
pub use crate::page_cache::etag;

/// Public pages run no script, and `script-src 'none'` blocks all of it, even
/// same-origin files. `'unsafe-inline'` styles are needed for the
/// colours and alignment `render::doc` writes into post bodies; embeds may
/// only come from the two video hosts the editor allows.
pub const PUBLIC_CSP: &str = "default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; font-src 'self'; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'";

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

/// Like [`page`] for any text document (feed, sitemap, robots.txt). The
/// response carries a [`Document`] extension, which makes it cacheable.
pub fn document(request: &HeaderMap, content_type: &'static str, body: String) -> Response {
    let tag = etag(body.as_bytes());
    let mut res = revalidated(
        request,
        StatusCode::OK,
        content_type,
        Bytes::from(body),
        &tag,
    );
    res.extensions_mut().insert(Document {
        content_type,
        etag: tag,
    });
    res
}

/// Marks a response built by [`document`]: the page cache stores only these.
#[derive(Clone, Debug)]
pub struct Document {
    pub content_type: &'static str,
    pub etag: String,
}

/// A page from the page cache, with the same headers as [`document`].
pub fn cached(request: &HeaderMap, page: &CachedPage) -> Response {
    let status = StatusCode::from_u16(page.status).unwrap_or(StatusCode::OK);
    revalidated(
        request,
        status,
        page.content_type,
        page.body.clone(),
        &page.etag,
    )
}

fn revalidated(
    request: &HeaderMap,
    status: StatusCode,
    content_type: &'static str,
    body: Bytes,
    tag: &str,
) -> Response {
    let mut res = if matches(request, tag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
    };
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if let Ok(value) = HeaderValue::from_str(tag) {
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

/// The plain `404` for paths that are not pages (assets, private prefixes):
/// no theme, `no-store` so no cache keeps the miss.
pub fn plain_not_found() -> Response {
    let mut res = AppError::NotFound.into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// The public `500`: plain text like [`AppError::Internal`], with the public
/// headers (`no-store`, the public CSP).
pub fn internal_error() -> Response {
    let mut res =
        AppError::Internal(anyhow::anyhow!("page body could not be read")).into_response();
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
    fn the_public_500_has_the_public_headers() {
        let res = internal_error();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(res.headers()[header::CONTENT_SECURITY_POLICY], PUBLIC_CSP);
    }

    #[test]
    fn public_csp_blocks_all_script() {
        assert!(PUBLIC_CSP.contains("script-src 'none'"));
        assert!(!PUBLIC_CSP.contains("script-src 'self'"));
    }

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
