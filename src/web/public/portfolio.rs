//! The published portfolio and its PDF. In single and local mode they are
//! the blog's `/portfolio` and `/portfolio/cv.pdf`. With a domain of its own
//! (`PORTFOLIO_HOST`) they are that domain's `/` and `/cv.pdf`, and the
//! addresses on the blog lead there. In split mode only the domain counts:
//! the blog's host serves neither.
//!
//! The uploaded page fills the window under a thin bar built here
//! (`frame::portfolio_page`); the theme has no part in it. While the page is
//! a draft both addresses answer like any unknown path, so nothing tells
//! that a draft exists.

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

use super::posts::page_src;
use super::{base_url, finish, headers, views};
use crate::app::AppState;
use crate::config::{Config, DeployMode, PORTFOLIO_PATH};
use crate::error::AppError;
use crate::services;
use crate::services::html_posts::HtmlView;
use crate::services::posts::PreviewPost;
use crate::web::files::FileBody;
use crate::web::frame::{self, BlogLink, Download, PortfolioPage};
use crate::web::middleware::percent_encode;
use crate::web::pages;

/// The PDF's address on the page's own domain.
const PDF_PATH: &str = "/cv.pdf";
/// The PDF's address on the blog.
const BLOG_PDF_PATH: &str = "/portfolio/cv.pdf";

/// Nothing in the file may run or load, even in a viewer that ignores
/// `attachment`.
const PDF_CSP: &str = "default-src 'none'; sandbox";

/// A redirect that is never stored: the domain can change.
fn moved(to: &str) -> Response {
    let mut res = Redirect::temporary(to).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// The published page.
async fn live(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    let post = services::posts::published_portfolio(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let view = post.html.as_ref().ok_or_else(not_html)?;
    let (title, summary) = (&post.title, &post.summary);
    let html = page(state, req_headers, title, summary, view, false).await?;
    let csp = headers::html_post_csp(&state.cfg, false);
    let res = headers::page_with_csp(req_headers, html, csp);
    Ok(headers::counted(res, Some(post.id)))
}

/// A preview of the portfolio `post`, published or not, with its download
/// button shown but inert. The caller sets the preview headers.
pub(super) async fn render_preview(
    state: &AppState,
    req_headers: &HeaderMap,
    post: &PreviewPost,
) -> Result<String, AppError> {
    let view = post.html.as_ref().ok_or_else(not_html)?;
    let (title, summary) = (&post.title, &post.summary);
    page(state, req_headers, title, summary, view, true).await
}

/// The import writes only HTML posts as the portfolio.
fn not_html() -> AppError {
    AppError::Internal(anyhow::anyhow!("the portfolio is not an HTML post"))
}

async fn page(
    state: &AppState,
    req_headers: &HeaderMap,
    title: &str,
    summary: &str,
    view: &HtmlView,
    preview: bool,
) -> Result<String, AppError> {
    let site = services::settings::site(&state.db).await?;
    let pdf = services::portfolio::stored_pdf(&state.portfolio_parts()).await?;
    let icon = services::site_images::branding(&state.db).await?.icon;
    let icon = icon.map(|icon| (icon.url(), icon.format.content_type()));
    let host = req_headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let base = base_url(&state.cfg, host);
    let home = format!("{base}/");
    let url = match state.cfg.portfolio_origin() {
        Some(origin) => format!("{origin}/"),
        None if state.cfg.portfolio_on_blog() => format!("{base}{PORTFOLIO_PATH}"),
        // Only the preview, which has no address of its own to name.
        None => home.clone(),
    };
    let mut src = page_src(state, view, preview);
    let own = state.cfg.portfolio_host.as_deref();
    if let Some(own) = own.filter(|_| state.cfg.mode == DeployMode::Split) {
        // Browsers keep the file with its policy, which names the domain
        // that may frame it: another domain, another address.
        src = format!("{src}?on={own}");
    }
    let blog = services::portfolio::link_to_blog(&state.db)
        .await?
        .then(|| BlogLink {
            name: &site.title,
            home: &home,
            icon: icon.as_ref().map(|(url, kind)| (url.as_str(), *kind)),
        });
    Ok(frame::portfolio_page(&PortfolioPage {
        language: site.language,
        title,
        description: summary,
        url: &url,
        src: &src,
        blog,
        download: pdf.as_ref().map(|pdf| Download {
            label: pdf
                .label
                .as_deref()
                .unwrap_or(services::portfolio::default_label(site.language)),
            url: (!preview).then_some(if state.cfg.portfolio_on_blog() {
                BLOG_PDF_PATH
            } else {
                PDF_PATH
            }),
        }),
    }))
}

/// The redirect from the PDF's address of before the portfolio had it, while
/// readers can download it, else `NotFound`.
pub(super) async fn pdf_moved(state: &AppState) -> Result<Response, AppError> {
    let to = pdf_url(&state.cfg).ok_or(AppError::NotFound)?;
    services::portfolio::published_pdf(&state.portfolio_parts())
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(moved(&to))
}

/// Where readers download the PDF, if they can anywhere.
fn pdf_url(cfg: &Config) -> Option<String> {
    match cfg.portfolio_origin() {
        Some(origin) => Some(format!("{origin}{PDF_PATH}")),
        None => cfg.portfolio_on_blog().then(|| BLOG_PDF_PATH.to_string()),
    }
}

/// The page on the blog. Not for the page cache: like on its own domain,
/// what it shows depends on a file on the disk.
pub(super) fn blog_routes() -> Router<AppState> {
    Router::new().route(PORTFOLIO_PATH, get(blog_show))
}

/// The PDF on the blog.
pub(super) fn blog_download_routes() -> Router<AppState> {
    Router::new().route(BLOG_PDF_PATH, get(blog_download))
}

async fn blog_show(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = blog_page(&state, &req_headers).await;
    finish(&state, &req_headers, PORTFOLIO_PATH, result).await
}

async fn blog_page(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    if state.cfg.portfolio_on_blog() {
        return live(state, req_headers).await;
    }
    let url = own_url(&state.cfg)?;
    services::posts::published_portfolio(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(moved(&url))
}

/// Where the addresses on the blog lead when the page has its own domain.
/// In split mode nowhere: they are unknown paths there.
fn own_url(cfg: &Config) -> Result<String, AppError> {
    cfg.portfolio_url()
        .filter(|_| cfg.mode != DeployMode::Split)
        .ok_or(AppError::NotFound)
}

async fn blog_download(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = if state.cfg.portfolio_on_blog() {
        send_pdf(&state, &req_headers).await
    } else {
        match own_url(&state.cfg) {
            Ok(_) => pdf_moved(&state).await,
            Err(err) => Err(err),
        }
    };
    finish(&state, &req_headers, BLOG_PDF_PATH, result).await
}

/// The page's own domain: the page, its PDF, the blog's icon and, unless
/// the pages have a host of their own, the page's files below `/p`. Every
/// other path is a plain `404` that does not name the blog. The page is not
/// kept in the page cache (its keys name the blog's host).
pub(crate) fn routes(state: &AppState) -> Router {
    let router = Router::new()
        .route("/", get(show))
        .route_layer(from_fn_with_state(state.clone(), views::count))
        .route(PDF_PATH, get(download))
        .merge(crate::web::site_images::routes())
        .fallback(|| async { headers::plain_not_found() })
        .with_state(state.clone());
    if state.cfg.mode == DeployMode::Split {
        return router;
    }
    // They serve the page's own files here, and no others.
    let files = pages::routes(state).with_state(state.clone());
    router.nest_service(pages::base_path(state.cfg.mode), files)
}

async fn show(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    plain(live(&state, &req_headers).await)
}

async fn download(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    plain(send_pdf(&state, &req_headers).await)
}

fn plain(result: Result<Response, AppError>) -> Response {
    match result {
        Ok(res) => res,
        Err(AppError::NotFound) => headers::plain_not_found(),
        Err(err) => err.into_response(),
    }
}

/// The PDF while the page is published and the file is there, else
/// `NotFound`.
async fn send_pdf(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    let (pdf, path) = services::portfolio::published_pdf(&state.portfolio_parts())
        .await?
        .ok_or(AppError::NotFound)?;
    let etag = format!("\"{}\"", pdf.sha256);
    let mut res = if headers::matches(req_headers, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let body = FileBody::open(&path)
            .await
            .map_err(|err| match err.kind() {
                // Removed since it was looked up.
                std::io::ErrorKind::NotFound => AppError::NotFound,
                _ => AppError::Internal(anyhow::anyhow!("cannot read {}: {err}", path.display())),
            })?;
        body.into_response("application/pdf", "no-cache")
    };
    let internal = |err: header::InvalidHeaderValue| AppError::Internal(err.into());
    let out = res.headers_mut();
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    out.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).map_err(internal)?,
    );
    out.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&attachment(&pdf.name)).map_err(internal)?,
    );
    out.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(PDF_CSP),
    );
    out.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(res)
}

/// `Content-Disposition` that saves the file as `name`: an ASCII fallback
/// for old browsers, then the exact name percent-encoded (RFC 6266).
fn attachment(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| match c {
            // `%` would make some browsers decode the fallback.
            '"' | '\\' | '%' | '/' => '_',
            ' '..='~' => c,
            _ => '_',
        })
        .collect();
    format!(
        "attachment; filename=\"{fallback}\"; filename*=UTF-8''{}",
        percent_encode(name)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_name_gives_one_ascii_header_value() {
        assert_eq!(
            attachment("CV \"Huy\"\r\n.pdf"),
            "attachment; filename=\"CV _Huy___.pdf\"; filename*=UTF-8''CV%20%22Huy%22%0D%0A.pdf"
        );
        for name in ["", "a\\\";b", "100%.pdf", "\u{0}\u{7f}é🙂", "a/b'(*)"] {
            let value = attachment(name);
            assert!(value.chars().all(|c| matches!(c, ' '..='~')), "{value}");
            assert_eq!(value.matches('"').count(), 2, "{value}");
            assert!(HeaderValue::from_str(&value).is_ok(), "{value}");
        }
    }
}
