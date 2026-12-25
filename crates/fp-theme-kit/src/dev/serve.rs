//! The pages the preview serves: every theme page (a sample render at the
//! path it stands for), the theme's assets from memory, the placeholder
//! images of the sample site, and the HTML post's frame.

use axum::extract::{Path, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use fp_theme::csp::{ASSET_CSP, PUBLIC_CSP, SANDBOX_CSP, extend_csp};
use fp_theme::{SAMPLE_COVER_640_URL, SAMPLE_COVER_URL};

use super::pages::{self, Problem};
use super::reload::{render_problem, report_problem};
use super::server::Shared;

/// Where the HTML post's frame points in the preview.
const FRAME_BASE: &str = "/_kit/pages";

/// The policy of the kit's own error page.
const ERROR_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";

/// The placeholder site logo (160 × 32) and icon (180 × 180).
const LOGO_PNG: &[u8] = include_bytes!("../../assets/logo.png");
const ICON_PNG: &[u8] = include_bytes!("../../assets/icon.png");

/// The sample cover (1200 × 675) and its 640 px variant, at the paths the
/// samples name ([`SAMPLE_COVER_URL`], [`SAMPLE_COVER_640_URL`]).
const COVER_JPG: &[u8] = include_bytes!("../../assets/cover.jpg");
const COVER_640_WEBP: &[u8] = include_bytes!("../../assets/cover-640.webp");

/// The sample page a path stands for, and whether it is the 404.
fn sample_for(path: &str, query: Option<&str>) -> &'static str {
    let segments: Vec<&str> = path.strip_prefix('/').unwrap_or(path).split('/').collect();
    match segments.as_slice() {
        [""] => "home",
        ["posts"] | ["page", _] => "page-2",
        ["posts", "kitchen-sink"] => "post-all-blocks",
        ["posts", "trang-html" | "bai-viet-3"] => "post-html",
        ["posts", slug] if !slug.is_empty() => "post",
        ["preview", rest @ ..] if rest.first().is_some_and(|s| !s.is_empty()) => "post-preview",
        ["tags"] => "tags",
        ["tags", slug] | ["tags", slug, "page", _] if !slug.is_empty() => "tag",
        ["about"] => "about",
        ["about-html"] => "about-html",
        ["about-preview"] => "about-preview",
        ["search"] => {
            let has_query = query
                .unwrap_or_default()
                .split('&')
                .any(|pair| pair.strip_prefix("q=").is_some_and(|q| !q.is_empty()));
            if has_query { "search" } else { "search-empty" }
        }
        _ => "not-found",
    }
}

pub(super) async fn theme_page(State(shared): State<Shared>, method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
            "",
        )
            .into_response();
    }
    let (loaded, settings) = shared.current().await;
    let loaded = match loaded {
        Ok(loaded) => loaded,
        Err(report) => return error_response(&report_problem(&report)),
    };
    let wanted = sample_for(uri.path(), uri.query());
    // A theme without `about.html` has no sample of the About page.
    let pages = loaded.theme.sample_pages();
    let (id, status) = if wanted != "not-found" && pages.iter().any(|page| page.id == wanted) {
        (wanted, StatusCode::OK)
    } else {
        ("not-found", StatusCode::NOT_FOUND)
    };
    let options = loaded.theme.resolve_options(&settings.options);
    match loaded.theme.render_sample(
        id,
        settings.language,
        settings.branding,
        settings.scheme,
        &options,
        FRAME_BASE,
    ) {
        Ok(html) => {
            let csp = if matches!(id, "post-html" | "about-html") {
                extend_csp(PUBLIC_CSP, "'self'", None)
            } else {
                PUBLIC_CSP.to_string()
            };
            page_response(status, &csp, html)
        }
        Err(err) => {
            let problem = render_problem(&err, &loaded, settings.describe(Some(&loaded.theme)));
            shared
                .dev
                .lock()
                .await
                .terminal
                .say(problem.one_line(), false);
            error_response(&problem)
        }
    }
}

pub(super) fn page_response(status: StatusCode, csp: &str, html: String) -> Response {
    let mut response = (status, html).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(csp) = HeaderValue::from_str(csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    response
}

fn error_response(problem: &Problem) -> Response {
    page_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        ERROR_CSP,
        pages::error_page(problem),
    )
}

/// `/assets/{theme}/{hash}/{*path}`: the loaded theme's file, from memory,
/// only when the hash is its current one.
pub(super) async fn asset(
    State(shared): State<Shared>,
    Path((theme, hash, path)): Path<(String, String, String)>,
) -> Response {
    let (loaded, _) = shared.current().await;
    let found = loaded.ok().and_then(|loaded| {
        (loaded.theme.name() == theme)
            .then(|| loaded.theme.asset(&hash, &path))
            .flatten()
            .map(|a| (a.content_type, a.bytes.clone()))
    });
    match found {
        Some((content_type, bytes)) => asset_response(content_type, bytes),
        None => not_found(),
    }
}

/// `/site/logo-{x}.png`, `/site/icon-{x}.png` and `/site/cover-{x}.jpg`:
/// the placeholders the sample site's logo, icon and cover point at (the
/// cover is the sample post cover).
pub(super) async fn site_image(Path(file): Path<String>) -> Response {
    let named = |prefix: &str, ext: &str| {
        file.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(ext))
            .is_some_and(|x| !x.is_empty())
    };
    if named("logo-", ".png") {
        asset_response("image/png", Bytes::from_static(LOGO_PNG))
    } else if named("icon-", ".png") {
        asset_response("image/png", Bytes::from_static(ICON_PNG))
    } else if named("cover-", ".jpg") {
        asset_response("image/jpeg", Bytes::from_static(COVER_JPG))
    } else {
        not_found()
    }
}

/// `/media/…`: the sample cover and its variant; nothing else.
pub(super) async fn media_image(uri: Uri) -> Response {
    match uri.path() {
        path if path == SAMPLE_COVER_URL => {
            asset_response("image/jpeg", Bytes::from_static(COVER_JPG))
        }
        path if path == SAMPLE_COVER_640_URL => {
            asset_response("image/webp", Bytes::from_static(COVER_640_WEBP))
        }
        _ => not_found(),
    }
}

fn asset_response(content_type: &'static str, bytes: Bytes) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_SECURITY_POLICY, ASSET_CSP),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            // A hash can come back while an author edits back and forth.
            (header::CACHE_CONTROL, "no-cache"),
        ],
        bytes,
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        "not found\n",
    )
        .into_response()
}

/// `/_kit/pages/{*path}`: the placeholder in the HTML post's frame.
pub(super) async fn frame() -> Response {
    page_response(StatusCode::OK, SANDBOX_CSP, pages::frame_page())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_map_onto_samples() {
        for (path, query, id) in [
            ("/", None, "home"),
            ("/posts", None, "page-2"),
            ("/page/3", None, "page-2"),
            ("/posts/kitchen-sink", None, "post-all-blocks"),
            ("/posts/trang-html", None, "post-html"),
            ("/posts/bai-viet-3", None, "post-html"),
            ("/posts/x", None, "post"),
            ("/posts/", None, "not-found"),
            ("/preview/42", None, "post-preview"),
            ("/preview/a/b", None, "post-preview"),
            ("/preview/", None, "not-found"),
            ("/tags", None, "tags"),
            ("/tags/x", None, "tag"),
            ("/tags/x/page/2", None, "tag"),
            ("/tags/x/page", None, "not-found"),
            ("/search", None, "search-empty"),
            ("/search", Some("q="), "search-empty"),
            ("/search", Some("a=1&q=ha+noi"), "search"),
            ("/about", None, "about"),
            ("/about-html", None, "about-html"),
            ("/about-preview", None, "about-preview"),
            ("/about/x", None, "not-found"),
            ("/feed.xml", None, "not-found"),
            ("/page", None, "not-found"),
        ] {
            assert_eq!(sample_for(path, query), id, "{path} {query:?}");
        }
    }
}
