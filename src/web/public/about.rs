//! `GET /about`: the published About page.
//!
//! The page goes through the theme's `about.html`, or `post.html` in a theme
//! without one. While the page is a draft its address answers like any
//! unknown path, so nothing tells that a draft exists.
//!
//! `GET /about/cv.pdf`, where the PDF was before the portfolio had it, leads
//! to the portfolio's.

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use minijinja::{Value, context};

use super::posts::{Framed, html_value, outline_value, page_src};
use super::{Request, finish, headers, portfolio, url};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::doc::Heading;
use crate::services;
use crate::services::html_posts::HtmlView;
use crate::services::posts::{PreviewPost, PublicPost};
use crate::web::frame;

/// The page's address.
pub(super) const PATH: &str = "/about";
const PDF_PATH: &str = "/about/cv.pdf";

/// The optional template of the theme contract.
const TEMPLATE: &str = "about.html";

/// The page, for the page cache.
pub(super) fn routes() -> Router<AppState> {
    Router::new().route(PATH, get(show))
}

/// The PDF's former address, outside the page cache.
pub(super) fn download_routes() -> Router<AppState> {
    Router::new().route(PDF_PATH, get(moved_pdf))
}

async fn show(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = render(&state, &req_headers).await;
    finish(&state, &req_headers, PATH, result).await
}

async fn render(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    let post = services::posts::published_about(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let post_id = post.id;
    let (html, framed) = render_page(state, req_headers, Page::live(post)).await?;
    let res = match framed {
        Framed::Nothing => headers::page(req_headers, html),
        Framed::WithListener | Framed::Bare => {
            let csp = headers::html_post_csp(&state.cfg, true);
            headers::page_with_csp(req_headers, html, csp)
        }
    };
    Ok(headers::counted(res, Some(post_id)))
}

/// A preview of the About page `post`, published or not. The caller sets
/// the preview headers.
pub(super) async fn render_preview(
    state: &AppState,
    req_headers: &HeaderMap,
    post: PreviewPost,
) -> Result<(String, Framed), AppError> {
    render_page(state, req_headers, Page::preview(post)).await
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
    path: String,
    preview: bool,
}

impl Page {
    fn live(post: PublicPost) -> Self {
        Self {
            title: post.title,
            summary: post.summary,
            published_at: post.published_at,
            body_html: post.body_html,
            outline: post.outline,
            reading_minutes: post.reading_minutes,
            kind: post.kind,
            html: post.html,
            path: PATH.to_string(),
            preview: false,
        }
    }

    fn preview(post: PreviewPost) -> Self {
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
    let (body_html, html, framed) = match &page.html {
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
        req.render(state, TEMPLATE, context! { about => no_buttons(), ..ctx })
            .await?
    } else {
        let ctx = context! { older => Value::from(()), newer => Value::from(()), ..ctx };
        req.render(state, "post.html", ctx).await?
    };
    Ok((rendered, framed))
}

/// `about` of the contract. The page has no buttons any more; the fields
/// stay, since a theme that reads a missing one fails.
fn no_buttons() -> Value {
    let none = || Value::from(());
    context! {
        button => context! {
            kind => "none",
            url => none(),
            label => none(),
            size_bytes => none(),
            updated_at => none(),
        },
        print => none(),
    }
}

async fn moved_pdf(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = portfolio::pdf_moved(&state).await;
    finish(&state, &req_headers, PDF_PATH, result).await
}
