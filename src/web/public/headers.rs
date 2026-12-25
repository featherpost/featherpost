//! Headers of public HTML pages: the public Content Security Policy,
//! `Cache-Control` and the `ETag` / `If-None-Match` revalidation.

use std::sync::LazyLock;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::config::Config;
use crate::error::AppError;
pub use crate::page_cache::etag;
use crate::page_cache::{CachedPage, View};
use crate::web::frame;
use crate::web::pages::PRINT_JS;

/// Public pages run no script, and `script-src 'none'` blocks all of it, even
/// same-origin files. `'unsafe-inline'` styles are needed for the
/// colours and alignment `render::doc` writes into post bodies; embeds may
/// only come from the two video hosts the editor allows. The value lives in
/// the theme library, which the theme kit's dev server shares.
pub use fp_theme::csp::PUBLIC_CSP;

/// True when an `If-None-Match` header lists `etag` (or is `*`). Weak
/// validators (`W/"..."`) match too, as RFC 9110 asks for GET.
pub(super) fn matches(headers: &HeaderMap, etag: &str) -> bool {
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

/// Like [`page`] with its own Content Security Policy instead of
/// [`PUBLIC_CSP`] (a page framing an HTML post). The policy is kept with
/// the page in the page cache, so a cache hit sends it too.
pub fn page_with_csp(request: &HeaderMap, html: String, csp: String) -> Response {
    build_document(request, "text/html; charset=utf-8", html, Some(csp))
}

/// Like [`page`] for any text document (feed, sitemap, robots.txt). The
/// response carries a [`Document`] extension, which makes it cacheable.
pub fn document(request: &HeaderMap, content_type: &'static str, body: String) -> Response {
    build_document(request, content_type, body, None)
}

fn build_document(
    request: &HeaderMap,
    content_type: &'static str,
    body: String,
    csp: Option<String>,
) -> Response {
    let tag = etag(body.as_bytes());
    let mut res = revalidated(
        request,
        StatusCode::OK,
        content_type,
        Bytes::from(body),
        &tag,
        csp.as_deref(),
    );
    res.extensions_mut().insert(Document {
        content_type,
        etag: tag,
        csp,
        view: None,
    });
    res
}

/// Marks a response built by [`document`]: the page cache stores only these.
#[derive(Clone, Debug)]
pub struct Document {
    pub content_type: &'static str,
    pub etag: String,
    /// The page's own policy; `None` is [`PUBLIC_CSP`].
    pub csp: Option<String>,
    /// Set by [`counted`].
    pub view: Option<View>,
}

/// Mark a page built by [`page`] or [`page_with_csp`] as one whose opening
/// counts as a view (of the post `post_id`, when it shows one). The mark is
/// kept with the page in the page cache; `views::count` reads it.
pub(super) fn counted(mut res: Response, post_id: Option<i64>) -> Response {
    let view = View { post_id };
    if let Some(document) = res.extensions_mut().get_mut::<Document>() {
        document.view = Some(view);
    }
    res.extensions_mut().insert(view);
    res
}

/// A page from the page cache, with the same headers as [`document`]
/// (its own policy included).
pub fn cached(request: &HeaderMap, page: &CachedPage) -> Response {
    let status = StatusCode::from_u16(page.status).unwrap_or(StatusCode::OK);
    let mut res = revalidated(
        request,
        status,
        page.content_type,
        page.body.clone(),
        &page.etag,
        page.csp.as_deref(),
    );
    if let Some(view) = page.view {
        res.extensions_mut().insert(view);
    }
    res
}

/// The policy of a public page showing an HTML post: [`PUBLIC_CSP`] with
/// `frame-src` extended by the pages origin and, when the page carries the
/// height listener (`listener`), `script-src` allowing only that script.
pub fn html_post_csp(cfg: &Config, listener: bool) -> String {
    let script = listener.then(frame::listener_hash);
    frame::extend_csp(PUBLIC_CSP, &frame::frame_source(cfg), script)
}

/// The policy of the About page's print page: its styles, the blog's fonts
/// and the images of the text, and [`PRINT_JS`] as the only script, by its
/// hash. No frames, forms or embedding.
pub(super) fn print_page_csp() -> String {
    static CSP: LazyLock<String> = LazyLock::new(|| {
        format!(
            "default-src 'none'; script-src {}; style-src 'self' 'unsafe-inline'; \
             img-src 'self' https: http: data:; font-src 'self'; base-uri 'none'; \
             form-action 'none'; frame-ancestors 'none'",
            frame::script_hash(PRINT_JS)
        )
    });
    CSP.clone()
}

fn revalidated(
    request: &HeaderMap,
    status: StatusCode,
    content_type: &'static str,
    body: Bytes,
    tag: &str,
    csp: Option<&str>,
) -> Response {
    let mut res = if matches(request, tag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
    };
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if content_type.starts_with("text/html") {
        // The light/dark choice is a cookie: a browser must not take the copy
        // it kept from before the choice, not even for its Back button.
        headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    }
    if let Ok(value) = HeaderValue::from_str(tag) {
        headers.insert(header::ETAG, value);
    }
    match csp.and_then(|csp| HeaderValue::from_str(csp).ok()) {
        Some(value) => {
            res.headers_mut()
                .insert(header::CONTENT_SECURITY_POLICY, value);
            res
        }
        None => with_csp(res),
    }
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
