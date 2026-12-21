//! `GET /tags`, `GET /tags/{slug}` and `GET /tags/{slug}/page/{n}`.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use minijinja::{Value, context};

use super::home::parse_page;
use super::{Request, finish, headers, post_item, tag_count, url};
use crate::app::AppState;
use crate::error::AppError;
use crate::services;

/// Posts per page of one tag.
const PER_PAGE: u32 = 10;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/tags", get(index))
        .route("/tags/{slug}", get(first))
        .route("/tags/{slug}/page/{n}", get(numbered))
}

async fn index(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = render_index(&state, &req_headers).await;
    finish(&state, &req_headers, "/tags", result).await
}

async fn render_index(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    let tags: Vec<Value> = services::tags::published_with_counts(&state.db)
        .await?
        .iter()
        .map(|tag| tag_count(&tag.name, &tag.slug, tag.count))
        .collect();
    let req = Request::load(state, req_headers).await?;
    let ctx = context! { tags => tags, ..req.ctx("/tags") };
    let html = req.render(state, "tags.html", ctx).await?;
    Ok(headers::counted(headers::page(req_headers, html), None))
}

async fn first(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    req_headers: HeaderMap,
) -> Response {
    let result = page(&state, &req_headers, &slug, 1).await;
    finish(&state, &req_headers, &format!("/tags/{slug}"), result).await
}

async fn numbered(
    State(state): State<AppState>,
    Path((slug, n)): Path<(String, String)>,
    req_headers: HeaderMap,
) -> Response {
    let result = match parse_page(&n) {
        // The redirect target is built from the slug: check it first.
        _ if !valid_slug(&slug) => Err(AppError::NotFound),
        // Page 1 lives at `/tags/{slug}` only.
        Some(1) => Ok((
            StatusCode::MOVED_PERMANENTLY,
            [(header::LOCATION, format!("/tags/{slug}"))],
        )
            .into_response()),
        Some(number) => page(&state, &req_headers, &slug, number).await,
        None => Err(AppError::NotFound),
    };
    finish(
        &state,
        &req_headers,
        &format!("/tags/{slug}/page/{n}"),
        result,
    )
    .await
}

fn page_path(slug: &str, number: u32) -> String {
    if number == 1 {
        format!("/tags/{slug}")
    } else {
        format!("/tags/{slug}/page/{number}")
    }
}

/// Slugs are lowercase ASCII letters, digits and `-`; anything else cannot
/// name a tag.
fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

async fn page(
    state: &AppState,
    req_headers: &HeaderMap,
    slug: &str,
    number: u32,
) -> Result<Response, AppError> {
    if !valid_slug(slug) {
        return Err(AppError::NotFound);
    }
    // A tag no published post uses is not found, like an unknown one.
    let (tag, listed) = services::posts::list_published_by_tag(&state.db, slug, number, PER_PAGE)
        .await?
        .ok_or(AppError::NotFound)?;
    let total_pages = listed.pages();
    if number > total_pages {
        return Err(AppError::NotFound);
    }
    let newer_url = (number > 1).then(|| url(page_path(slug, number - 1)));
    let older_url = (number < total_pages).then(|| url(page_path(slug, number + 1)));
    let req = Request::load(state, req_headers).await?;
    let ctx = context! {
        tag => context! { name => tag.name.as_str(), slug => tag.slug.as_str() },
        posts => listed.items.iter().map(|item| post_item(&state.cfg, &req.base, item)).collect::<Vec<_>>(),
        page => context! { number => number, total_pages => total_pages, newer_url => newer_url, older_url => older_url },
        ..req.ctx(&page_path(slug, number))
    };
    let html = req.render(state, "tag.html", ctx).await?;
    Ok(headers::counted(headers::page(req_headers, html), None))
}
