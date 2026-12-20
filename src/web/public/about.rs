//! `GET /about`: the published About page, and `GET /about/cv.pdf`: its PDF.
//!
//! The page goes through the theme's `about.html`. A theme without one gets
//! `post.html`, with the button put at the start of `post.body_html`
//! ([`action_html`]). While the page is a draft both addresses answer like
//! any unknown path, so nothing tells that a draft exists.

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use minijinja::{Value, context};

use super::posts::{Framed, html_value, outline_value, page_src};
use super::{Request, about_print, finish, headers, url};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::doc::Heading;
use crate::render::xml::{escape_attr, escape_text};
use crate::services;
use crate::services::about::Pdf;
use crate::services::html_posts::HtmlView;
use crate::services::posts::{PreviewPost, PublicPost};
use crate::web::files::FileBody;
use crate::web::frame;
use crate::web::middleware::percent_encode;
use fp_theme::SiteLanguage;

/// The page's address.
pub(super) const PATH: &str = "/about";
const PDF_PATH: &str = "/about/cv.pdf";

/// The optional template of the theme contract.
const TEMPLATE: &str = "about.html";

/// The download button's label in a theme without `about.html`, whose
/// catalogs do not have it, when the owner set none: English, Vietnamese.
const DOWNLOAD_LABEL: (&str, &str) = ("Download PDF", "Tải PDF");
/// The same for the print button, the only one without a PDF.
const PRINT_LABEL: (&str, &str) = ("Print / Save as PDF", "In / Lưu PDF");
/// The same for the second button next to the download: the page's print
/// version.
const PRINT_PAGE_LABEL: (&str, &str) = ("Print page", "In trang");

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
    let post = services::posts::published_about(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let pdf = services::about::stored_pdf(&state.about_parts()).await?;
    let post_id = post.id;
    let (html, framed) = render_page(state, req_headers, Page::live(post, pdf)).await?;
    let res = match framed {
        Framed::Nothing => headers::page(req_headers, html),
        Framed::WithListener | Framed::Bare => {
            let csp = headers::html_post_csp(&state.cfg, true);
            headers::page_with_csp(req_headers, html, csp)
        }
    };
    Ok(headers::counted(res, Some(post_id)))
}

/// A preview of the About page `post`, published or not, with its button
/// shown but inert. The caller sets the preview headers.
pub(super) async fn render_preview(
    state: &AppState,
    req_headers: &HeaderMap,
    post: PreviewPost,
) -> Result<(String, Framed), AppError> {
    let pdf = services::about::stored_pdf(&state.about_parts()).await?;
    render_page(state, req_headers, Page::preview(post, pdf)).await
}

/// What the page shows, live or in a preview.
struct Page {
    title: String,
    summary: String,
    published_at: String,
    /// Sanitised HTML; empty for an HTML page.
    body_html: String,
    outline: Vec<Heading>,
    reading_minutes: u32,
    kind: String,
    html: Option<HtmlView>,
    pdf: Option<Pdf>,
    path: String,
    preview: bool,
}

impl Page {
    fn live(post: PublicPost, pdf: Option<Pdf>) -> Self {
        Self {
            title: post.title,
            summary: post.summary,
            published_at: post.published_at,
            body_html: post.body_html,
            outline: post.outline,
            reading_minutes: post.reading_minutes,
            kind: post.kind,
            html: post.html,
            pdf,
            path: PATH.to_string(),
            preview: false,
        }
    }

    fn preview(post: PreviewPost, pdf: Option<Pdf>) -> Self {
        Self {
            path: format!("/preview/{}", post.id),
            title: post.title,
            summary: post.summary,
            published_at: post.published_at,
            body_html: post.body_html,
            outline: post.outline,
            reading_minutes: post.reading_minutes,
            kind: post.kind,
            html: post.html,
            pdf,
            preview: true,
        }
    }
}

/// Render the page through the theme. An HTML page is always embedded,
/// whatever its display mode says.
async fn render_page(
    state: &AppState,
    req_headers: &HeaderMap,
    page: Page,
) -> Result<(String, Framed), AppError> {
    let (mut body_html, html, framed) = match &page.html {
        Some(view) => {
            let src = page_src(state, view, page.preview);
            (
                frame::embedded_html(&src, &page.title),
                html_value(view, &src),
                Framed::WithListener,
            )
        }
        None => (
            services::media_html::enrich_body(&state.db, page.body_html).await?,
            Value::from(()),
            Framed::Nothing,
        ),
    };
    let req = Request::load(state, req_headers).await?;
    let own_template = req.theme.has_template(TEMPLATE);
    if !own_template {
        let action = action_html(req.site.language, page.pdf.as_ref(), page.preview);
        body_html.insert_str(0, &action);
    }
    let ctx = context! {
        post => context! {
            title => page.title,
            summary => page.summary,
            url => url(page.path.clone()),
            slug => "",
            published_at => page.published_at,
            body_html => body_html,
            tags => Vec::<Value>::new(),
            outline => outline_value(&page.outline),
            reading_minutes => page.reading_minutes,
            kind => page.kind,
            html => html,
            cover => Value::from(()),
        },
        preview => page.preview,
        ..req.ctx(&page.path)
    };
    let rendered = if own_template {
        let about = about_value(page.pdf.as_ref(), page.preview);
        req.render(state, TEMPLATE, context! { about => about, ..ctx })
            .await?
    } else {
        let ctx = context! { older => Value::from(()), newer => Value::from(()), ..ctx };
        req.render(state, "post.html", ctx).await?
    };
    Ok((rendered, framed))
}

/// Where the button leads; `None` in a preview, where it does nothing.
fn button_path(has_pdf: bool, preview: bool) -> Option<&'static str> {
    match (preview, has_pdf) {
        (true, _) => None,
        (false, true) => Some(PDF_PATH),
        (false, false) => Some(about_print::PATH),
    }
}

/// `about` of the contract: `button`, the download with a PDF (and the
/// owner's `label`, if any) or else the print version; with a PDF, `print`
/// is the second button, to the print version.
fn about_value(pdf: Option<&Pdf>, preview: bool) -> Value {
    let print_url = || button_path(false, preview).map(|path| url(path.to_string()));
    context! {
        button => context! {
            kind => if pdf.is_some() { "pdf" } else { "print" },
            url => button_path(pdf.is_some(), preview).map(|path| url(path.to_string())),
            label => pdf.and_then(|pdf| pdf.label.as_deref()),
            size_bytes => pdf.map(|pdf| pdf.size),
            updated_at => pdf.map(|pdf| pdf.uploaded_at.as_str()),
        },
        print => pdf.map(|_| context! { url => print_url() }),
    }
}

/// The buttons for a theme without `about.html`, as the first element of
/// `post.body_html`: the download (with the owner's label) and the print
/// version with a PDF, else the print version alone. The class is part of
/// the contract.
fn action_html(language: SiteLanguage, pdf: Option<&Pdf>, preview: bool) -> String {
    let say = |(en, vi): (&'static str, &'static str)| match language {
        SiteLanguage::En => en,
        SiteLanguage::Vi => vi,
    };
    let print = |label: &str| {
        let attributes = match button_path(false, preview) {
            None => "aria-disabled=\"true\"".to_string(),
            Some(path) => format!(
                "href=\"{}\" target=\"_blank\" rel=\"noopener\"",
                escape_attr(path)
            ),
        };
        format!("<a {attributes}>{}</a>", escape_text(label))
    };
    let links = match pdf {
        None => print(say(PRINT_LABEL)),
        Some(pdf) => {
            let attributes = match button_path(true, preview) {
                None => "aria-disabled=\"true\"".to_string(),
                Some(path) => format!("href=\"{}\"", escape_attr(path)),
            };
            let label = pdf.label.as_deref().unwrap_or(say(DOWNLOAD_LABEL));
            format!(
                "<a {attributes}>{}</a> {}",
                escape_text(label),
                print(say(PRINT_PAGE_LABEL))
            )
        }
    };
    format!("<p class=\"fp-about-action\">{links}</p>")
}

async fn download(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = send_pdf(&state, &req_headers).await;
    finish(&state, &req_headers, PDF_PATH, result).await
}

/// The PDF while the page is published and the file is there, else
/// `NotFound`.
async fn send_pdf(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    let (pdf, path) = services::about::published_pdf(&state.about_parts())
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

    fn pdf(label: Option<&str>) -> Pdf {
        Pdf {
            sha256: "a".into(),
            name: "a.pdf".into(),
            size: 1,
            uploaded_at: "2026-12-01T00:00:00Z".into(),
            stale: false,
            missing: false,
            label: label.map(str::to_string),
        }
    }

    #[test]
    fn the_fallback_buttons_follow_pdf_label_language_and_preview() {
        let print = "<a href=\"/about/print\" target=\"_blank\" rel=\"noopener\">";
        assert_eq!(
            action_html(SiteLanguage::Vi, Some(&pdf(None)), false),
            format!(
                "<p class=\"fp-about-action\"><a href=\"/about/cv.pdf\">Tải PDF</a> {print}In trang</a></p>"
            )
        );
        let own = action_html(SiteLanguage::En, Some(&pdf(Some("My <portfolio>"))), false);
        assert!(own.contains(">My &lt;portfolio&gt;</a> "), "{own}");
        assert!(own.contains("Print page</a>"), "{own}");
        let alone = action_html(SiteLanguage::En, None, false);
        assert_eq!(
            alone,
            format!("<p class=\"fp-about-action\">{print}Print / Save as PDF</a></p>")
        );
        assert!(!action_html(SiteLanguage::En, Some(&pdf(None)), true).contains("href"));
    }
}
