//! `GET /posts/{slug}`: one published post. An HTML post is framed in the
//! theme's `post.html` (embedded) or shown on a bare page (full screen),
//! see `web::frame`.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use minijinja::{Value, context};

use super::{Request, about, cover_value, finish, headers, portfolio, tag_ref, url};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::doc::Heading;
use crate::services;
use crate::services::html_posts::{DisplayMode, HtmlView};
use crate::services::posts::{PostLink, Special};
use crate::web::{frame, pages};

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/posts/{slug}", get(show))
}

async fn show(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    req_headers: HeaderMap,
) -> Response {
    let path = format!("/posts/{slug}");
    let result = render(&state, &req_headers, &slug, &path).await;
    finish(&state, &req_headers, &path, result).await
}

async fn render(
    state: &AppState,
    req_headers: &HeaderMap,
    slug: &str,
    path: &str,
) -> Result<Response, AppError> {
    // Drafts, scheduled and trashed posts are not found, like unknown slugs.
    let post = services::posts::published_by_slug(&state.db, slug)
        .await?
        .ok_or(AppError::NotFound)?;
    let shown = post
        .html
        .as_ref()
        .map(|view| (view, page_src(state, view, false)));
    if let Some((view, src)) = &shown
        && view.mode == DisplayMode::Fullscreen
    {
        let site = services::settings::site(&state.db).await?;
        let page = frame::fullscreen_page(site.language.code(), &site.title, &post.title, src);
        let csp = headers::html_post_csp(&state.cfg, false);
        let res = headers::page_with_csp(req_headers, page, csp);
        return Ok(headers::counted(res, Some(post.id)));
    }
    let (body_html, html) = match &shown {
        Some((view, src)) => (
            frame::embedded_html(src, &post.title),
            html_value(view, src),
        ),
        None => (
            services::media_html::enrich_body(&state.db, post.body_html).await?,
            Value::from(()),
        ),
    };
    let (older, newer) = services::posts::neighbours(&state.db, post.id).await?;
    let cover = services::media_html::post_cover(&state.db, post.id).await?;
    let req = Request::load(state, req_headers).await?;
    let ctx = context! {
        post => context! {
            title => post.title,
            summary => post.summary,
            url => url(path.to_string()),
            slug => post.slug,
            published_at => post.published_at,
            body_html => body_html,
            tags => post.tags.iter().map(|t| tag_ref(&t.name, &t.slug)).collect::<Vec<_>>(),
            outline => outline_value(&post.outline),
            reading_minutes => post.reading_minutes,
            kind => post.kind,
            html => html,
            cover => cover.as_ref().map(|cover| cover_value(cover, &req.base)),
        },
        older => older.map(link),
        newer => newer.map(link),
        preview => false,
        ..req.ctx(path)
    };
    let rendered = req.render(state, "post.html", ctx).await?;
    let res = match shown {
        Some(_) => {
            let csp = headers::html_post_csp(&state.cfg, true);
            headers::page_with_csp(req_headers, rendered, csp)
        }
        None => headers::page(req_headers, rendered),
    };
    Ok(headers::counted(res, Some(post.id)))
}

/// The URL the frame of an HTML post loads: the public URL of its current
/// version, or for a preview a signed preview URL of that version.
pub(super) fn page_src(state: &AppState, view: &HtmlView, preview: bool) -> String {
    if preview {
        pages::preview_page_url(state, view.post_id, view.version, &view.entry)
    } else {
        pages::page_url(&state.cfg, view.post_id, view.version, &view.entry)
    }
}

/// `post.html` of the contract for an HTML post: `{ url, mode }`, where
/// `url` is the page the frame loads (`src`): the public URL, or in a
/// preview the signed preview URL, so a theme's "full screen" link also
/// opens a draft.
pub(super) fn html_value(view: &HtmlView, src: &str) -> Value {
    context! { url => url(src.to_string()), mode => view.mode.as_str() }
}

/// `post.outline` of the contract.
pub(super) fn outline_value(outline: &[Heading]) -> Vec<Value> {
    outline
        .iter()
        .map(|h| context! { level => h.level, id => h.id.as_str(), text => h.text.as_str() })
        .collect()
}

/// What a rendered preview frames, so its caller can set the policy.
pub(crate) enum Framed {
    /// A text post: nothing.
    Nothing,
    /// An embedded HTML post: a frame and the height listener.
    WithListener,
    /// A full-screen HTML post or the portfolio: the bare page, a frame and no script.
    Bare,
}

/// A preview of `post` through `post.html`: the post's newest text with the
/// theme's preview banner, no neighbours. Not cached, not run through the
/// page cache; the caller sets the preview headers. An HTML post frames a
/// signed preview URL of its current version, embedded or on the bare
/// full-screen page as its display mode says. A special page is shown as
/// its own address shows it.
pub(crate) async fn render_preview(
    state: &AppState,
    req_headers: &HeaderMap,
    post: services::posts::PreviewPost,
) -> Result<(String, Framed), AppError> {
    match post.special {
        Some(Special::About) => return about::render_preview(state, req_headers, post).await,
        Some(Special::Portfolio) => {
            let page = portfolio::render_preview(state, req_headers, &post).await?;
            return Ok((page, Framed::Bare));
        }
        None => {}
    }
    let path = format!("/preview/{}", post.id);
    let shown = post
        .html
        .as_ref()
        .map(|view| (view, page_src(state, view, true)));
    if let Some((view, src)) = &shown
        && view.mode == DisplayMode::Fullscreen
    {
        let site = services::settings::site(&state.db).await?;
        let page = frame::fullscreen_page(site.language.code(), &site.title, &post.title, src);
        return Ok((page, Framed::Bare));
    }
    let (body_html, html, framed) = match &shown {
        Some((view, src)) => (
            frame::embedded_html(src, &post.title),
            html_value(view, src),
            Framed::WithListener,
        ),
        None => (
            services::media_html::enrich_body(&state.db, post.body_html).await?,
            Value::from(()),
            Framed::Nothing,
        ),
    };
    let cover = services::media_html::post_cover(&state.db, post.id).await?;
    let req = Request::load(state, req_headers).await?;
    let ctx = context! {
        post => context! {
            title => post.title,
            summary => post.summary,
            url => url(path.clone()),
            slug => "",
            published_at => post.published_at,
            body_html => body_html,
            tags => post.tags.iter().map(|t| tag_ref(&t.name, &t.slug)).collect::<Vec<_>>(),
            outline => outline_value(&post.outline),
            reading_minutes => post.reading_minutes,
            kind => post.kind,
            html => html,
            cover => cover.as_ref().map(|cover| cover_value(cover, &req.base)),
        },
        older => Value::from(()),
        newer => Value::from(()),
        preview => true,
        ..req.ctx(&path)
    };
    Ok((req.render(state, "post.html", ctx).await?, framed))
}

/// `PostLink` of the contract.
fn link(post: PostLink) -> Value {
    context! { title => post.title, url => url(format!("/posts/{}", post.slug)), slug => post.slug }
}
