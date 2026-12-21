//! `GET /`, `GET /posts` and `GET /page/{n}`: published posts, newest
//! first. The front page opens with the newest post; `/posts` is the plain
//! list, and `/page/{n}` continues it.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use minijinja::{Value, context};

use super::{Request, finish, headers, post_item, tag_count, url};
use crate::app::AppState;
use crate::error::AppError;
use crate::services;

/// Posts per page, the lead post included.
const PER_PAGE: u32 = 10;
/// Tags in the sidebar, most used first.
const SIDEBAR_TAGS: usize = 20;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(home))
        .route("/posts", get(posts))
        .route("/page/{n}", get(numbered))
}

async fn home(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = list(&state, &req_headers, 1, true).await;
    finish(&state, &req_headers, "/", result).await
}

async fn posts(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = list(&state, &req_headers, 1, false).await;
    finish(&state, &req_headers, "/posts", result).await
}

async fn numbered(
    State(state): State<AppState>,
    Path(n): Path<String>,
    req_headers: HeaderMap,
) -> Response {
    let result = match parse_page(&n) {
        // Page 1 of the list lives at `/posts`.
        Some(1) => Ok((
            StatusCode::MOVED_PERMANENTLY,
            [(header::LOCATION, "/posts")],
        )
            .into_response()),
        Some(number) => list(&state, &req_headers, number, false).await,
        None => Err(AppError::NotFound),
    };
    finish(&state, &req_headers, &format!("/page/{n}"), result).await
}

/// A page number as written in a URL: digits only, no leading zero, from 1.
pub(super) fn parse_page(text: &str) -> Option<u32> {
    if text.is_empty() || text.starts_with('0') || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn page_path(number: u32) -> String {
    if number == 1 {
        "/posts".to_string()
    } else {
        format!("/page/{number}")
    }
}

/// One page of posts. `front` is the front page: it opens with the newest
/// post, shown once, and lives at `/`.
async fn list(
    state: &AppState,
    req_headers: &HeaderMap,
    number: u32,
    front: bool,
) -> Result<Response, AppError> {
    let listed = services::posts::list_published(&state.db, number, PER_PAGE).await?;
    let total_pages = listed.pages();
    if number > total_pages {
        return Err(AppError::NotFound);
    }
    let req = Request::load(state, req_headers).await?;
    let mut items: Vec<Value> = listed
        .items
        .iter()
        .map(|item| post_item(&state.cfg, &req.base, item))
        .collect();
    let lead = if front && !items.is_empty() {
        Some(items.remove(0))
    } else {
        None
    };
    let tags: Vec<Value> = services::tags::published_with_counts(&state.db)
        .await?
        .iter()
        .take(SIDEBAR_TAGS)
        .map(|tag| tag_count(&tag.name, &tag.slug, tag.count))
        .collect();
    let newer_url = (number > 1).then(|| url(page_path(number - 1)));
    let older_url = (number < total_pages).then(|| url(page_path(number + 1)));

    let path = if front {
        "/".to_string()
    } else {
        page_path(number)
    };
    let ctx = context! {
        posts => items,
        lead => lead,
        page => context! { number => number, total_pages => total_pages, newer_url => newer_url, older_url => older_url },
        tags => tags,
        ..req.ctx(&path)
    };
    let html = req.render(state, "index.html", ctx).await?;
    Ok(headers::counted(headers::page(req_headers, html), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_numbers() {
        assert_eq!(parse_page("2"), Some(2));
        assert_eq!(parse_page("1"), Some(1));
        for bad in [
            "",
            "0",
            "02",
            "-1",
            "+2",
            "abc",
            "99999999999999999999",
            "2 ",
        ] {
            assert_eq!(parse_page(bad), None, "{bad}");
        }
    }
}
