//! `GET /posts/{slug}`: one published post.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use minijinja::{Value, context};

use super::{Request, finish, headers, tag_ref, url};
use crate::app::AppState;
use crate::error::AppError;
use crate::services;
use crate::services::posts::PostLink;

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
    let (older, newer) = services::posts::neighbours(&state.db, post.id).await?;
    let req = Request::load(state, req_headers).await?;
    let ctx = context! {
        post => context! {
            title => post.title,
            summary => post.summary,
            url => url(path.to_string()),
            slug => post.slug,
            published_at => post.published_at,
            body_html => post.body_html,
            tags => post.tags.iter().map(|t| tag_ref(&t.name, &t.slug)).collect::<Vec<_>>(),
            outline => post
                .outline
                .iter()
                .map(|h| context! { level => h.level, id => h.id.as_str(), text => h.text.as_str() })
                .collect::<Vec<_>>(),
            reading_minutes => post.reading_minutes,
        },
        older => older.map(link),
        newer => newer.map(link),
        preview => false,
        ..req.ctx(state, path)
    };
    let html = state.theme.render("post.html", ctx)?;
    Ok(headers::page(req_headers, html))
}

/// A preview of `post` through `post.html`: the post's newest text with the
/// theme's preview banner, no neighbours. Not cached, not run through the
/// page cache; the caller sets the preview headers.
pub(crate) async fn render_preview(
    state: &AppState,
    req_headers: &HeaderMap,
    post: services::posts::PreviewPost,
) -> Result<String, AppError> {
    let path = format!("/preview/{}", post.id);
    let req = Request::load(state, req_headers).await?;
    let ctx = context! {
        post => context! {
            title => post.title,
            summary => post.summary,
            url => url(path.clone()),
            slug => "",
            published_at => post.published_at,
            body_html => post.body_html,
            tags => post.tags.iter().map(|t| tag_ref(&t.name, &t.slug)).collect::<Vec<_>>(),
            outline => post
                .outline
                .iter()
                .map(|h| context! { level => h.level, id => h.id.as_str(), text => h.text.as_str() })
                .collect::<Vec<_>>(),
            reading_minutes => post.reading_minutes,
        },
        older => Value::from(()),
        newer => Value::from(()),
        preview => true,
        ..req.ctx(state, &path)
    };
    Ok(state.theme.render("post.html", ctx)?)
}

/// `PostLink` of the contract.
fn link(post: PostLink) -> Value {
    context! { title => post.title, url => url(format!("/posts/{}", post.slug)), slug => post.slug }
}
