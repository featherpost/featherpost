//! `GET /portfolio`: the published portfolio, and `GET /portfolio/cv.pdf`:
//! its PDF.
//!
//! The uploaded page fills the window under a thin bar built here
//! (`frame::portfolio_page`); the theme has no part in it. While the page is
//! a draft both addresses answer like any unknown path, so nothing tells
//! that a draft exists.
//!
//! With a domain of its own the page is that domain's `/` and the PDF its
//! `/cv.pdf` ([`own_host_routes`]); the addresses on the blog lead there.

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

use super::posts::page_src;
use super::{base_url, finish, headers, views};
use crate::app::AppState;
use crate::config::DeployMode;
use crate::error::AppError;
use crate::services;
use crate::services::html_posts::HtmlView;
use crate::services::posts::PreviewPost;
use crate::web::files::FileBody;
use crate::web::frame::{self, BlogLink, Download, PortfolioPage};
use crate::web::middleware::percent_encode;
use crate::web::pages;

/// The page's address.
pub(super) const PATH: &str = "/portfolio";
pub(super) const PDF_PATH: &str = "/portfolio/cv.pdf";
/// The PDF on the page's own domain.
const OWN_PDF_PATH: &str = "/cv.pdf";

/// Nothing in the file may run or load, even in a viewer that ignores
/// `attachment`.
const PDF_CSP: &str = "default-src 'none'; sandbox";

/// The page, for the page cache.
pub(super) fn routes() -> Router<AppState> {
    Router::new().route(PATH, get(show))
}

/// The PDF, streamed from disk: kept outside the page cache.
pub(super) fn download_routes() -> Router<AppState> {
    Router::new().route(PDF_PATH, get(download))
}

async fn show(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = render(&state, &req_headers).await;
    finish(&state, &req_headers, PATH, result).await
}

async fn render(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    if let Some(host) = own_host(state).await? {
        services::portfolio::published_id(&state.db)
            .await?
            .ok_or(AppError::NotFound)?;
        return Ok(moved(&format!("https://{host}/")));
    }
    live(state, req_headers, None).await
}

/// The page's own domain, if it has one.
async fn own_host(state: &AppState) -> Result<Option<String>, AppError> {
    Ok(services::portfolio::own_host(&state.cfg, &state.db).await?)
}

/// A redirect that is never stored: the domain can change at any time.
pub(super) fn moved(to: &str) -> Response {
    let mut res = Redirect::temporary(to).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// Where the menu leads.
pub(super) async fn menu_url(state: &AppState) -> Result<String, AppError> {
    Ok(match own_host(state).await? {
        Some(host) => format!("https://{host}/"),
        None => PATH.to_string(),
    })
}

/// Where the PDF is.
pub(super) async fn pdf_url(state: &AppState) -> Result<String, AppError> {
    Ok(match own_host(state).await? {
        Some(host) => format!("https://{host}{OWN_PDF_PATH}"),
        None => PDF_PATH.to_string(),
    })
}

/// The published page, on the blog or on its `own` domain.
async fn live(
    state: &AppState,
    req_headers: &HeaderMap,
    own: Option<&str>,
) -> Result<Response, AppError> {
    let post = services::posts::published_portfolio(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let view = post.html.as_ref().ok_or_else(not_html)?;
    let html = page(
        state,
        req_headers,
        &post.title,
        &post.summary,
        view,
        own,
        false,
    )
    .await?;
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
    let own = own_host(state).await?;
    let (title, summary) = (&post.title, &post.summary);
    page(
        state,
        req_headers,
        title,
        summary,
        view,
        own.as_deref(),
        true,
    )
    .await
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
    own: Option<&str>,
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
    let (url, home, pdf_path) = match own {
        Some(own) => (format!("https://{own}/"), format!("{base}/"), OWN_PDF_PATH),
        None => (format!("{base}{PATH}"), "/".to_string(), PDF_PATH),
    };
    let mut src = page_src(state, view, preview);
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
            url: (!preview).then_some(pdf_path),
        }),
    }))
}

async fn download(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = pdf_here_or_moved(&state, &req_headers).await;
    finish(&state, &req_headers, PDF_PATH, result).await
}

async fn pdf_here_or_moved(
    state: &AppState,
    req_headers: &HeaderMap,
) -> Result<Response, AppError> {
    if own_host(state).await?.is_none() {
        return send_pdf(state, req_headers).await;
    }
    pdf_moved(state).await
}

/// The redirect to the PDF while readers can download it, else `NotFound`.
pub(super) async fn pdf_moved(state: &AppState) -> Result<Response, AppError> {
    services::portfolio::published_pdf(&state.portfolio_parts())
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(moved(&pdf_url(state).await?))
}

/// The page's own domain: the page, its PDF, the blog's icon and, unless
/// the pages have a host of their own, the page's files below `/p`. Every
/// other path is a plain `404` that does not name the blog. The page is not
/// kept in the page cache (its keys name the blog's host).
pub(crate) fn own_host_routes(state: &AppState) -> Router {
    let router = Router::new()
        .route("/", get(own_page))
        .route_layer(from_fn_with_state(state.clone(), views::count))
        .route(OWN_PDF_PATH, get(own_pdf))
        .merge(crate::web::site_images::routes())
        .fallback(|| async { headers::plain_not_found() })
        .with_state(state.clone());
    if state.cfg.mode == DeployMode::Split {
        return router;
    }
    let files = pages::routes(state)
        .with_state(state.clone())
        .layer(from_fn_with_state(state.clone(), only_own_files));
    router.nest_service(pages::base_path(state.cfg.mode), files)
}

async fn own_page(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = async {
        let own = own_host(&state).await?.ok_or(AppError::NotFound)?;
        live(&state, &req_headers, Some(&own)).await
    };
    plain(result.await)
}

async fn own_pdf(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    plain(send_pdf(&state, &req_headers).await)
}

fn plain(result: Result<Response, AppError>) -> Response {
    match result {
        Ok(res) => res,
        Err(AppError::NotFound) => headers::plain_not_found(),
        Err(err) => err.into_response(),
    }
}

/// Of the files of HTML posts, the domain serves the page's own.
async fn only_own_files(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let first = req.uri().path().trim_start_matches('/').split('/').next();
    let first = first.unwrap_or_default().to_string();
    if first != "_featherpost" {
        match services::portfolio::published_id(&state.db).await {
            Ok(Some(id)) if id.to_string() == first => {}
            Ok(_) => return headers::plain_not_found(),
            Err(err) => return AppError::from(err).into_response(),
        }
    }
    next.run(req).await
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
