//! `GET /search?q=&page=`: search published posts. Never cached.

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use minijinja::context;
use serde::Deserialize;

use super::home::parse_page;
use super::{Request, finish, headers, post_item, url};
use crate::app::AppState;
use crate::error::AppError;
use crate::services;

/// Results per page.
const PER_PAGE: u32 = 10;
/// Longest query used, in characters; the rest is cut.
const MAX_QUERY_CHARS: usize = 200;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/search", get(search))
}

#[derive(Deserialize)]
struct Params {
    q: Option<String>,
    page: Option<String>,
}

async fn search(
    State(state): State<AppState>,
    Query(params): Query<Params>,
    req_headers: HeaderMap,
) -> Response {
    let result = render(&state, &req_headers, params).await;
    finish(&state, &req_headers, "/search", result).await
}

/// The path of results page `number` for `query`.
fn page_path(query: &str, number: u32) -> String {
    let mut pairs = vec![("q", query.to_string())];
    if number > 1 {
        pairs.push(("page", number.to_string()));
    }
    let encoded = serde_urlencoded::to_string(&pairs).unwrap_or_default();
    format!("/search?{encoded}")
}

async fn render(
    state: &AppState,
    req_headers: &HeaderMap,
    params: Params,
) -> Result<Response, AppError> {
    let query: String = params
        .q
        .as_deref()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(MAX_QUERY_CHARS)
        .collect();
    // A bad page number reads as the first page.
    let number = params.page.as_deref().and_then(parse_page).unwrap_or(1);
    let listed = services::posts::search_published(&state.db, &query, number, PER_PAGE).await?;
    let total_pages = listed.pages();
    if number > total_pages {
        return Err(AppError::NotFound);
    }
    let newer_url = (number > 1).then(|| url(page_path(&query, number - 1)));
    let older_url = (number < total_pages).then(|| url(page_path(&query, number + 1)));
    let req = Request::load(state, req_headers).await?;
    let ctx = context! {
        query => query.as_str(),
        posts => listed.items.iter().map(post_item).collect::<Vec<_>>(),
        page => context! { number => number, total_pages => total_pages, newer_url => newer_url, older_url => older_url },
        total => listed.total,
        ..req.ctx(state, "/search")
    };
    let html = state.theme.render("search.html", ctx)?;
    Ok(headers::uncached(StatusCode::OK, html))
}
