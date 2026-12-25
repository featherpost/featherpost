//! `GET /search?q=&page=`: search published posts. Never cached.

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use minijinja::{Value, context};

use super::home::parse_page;
use super::{Request, finish, headers, post_item, url};
use crate::app::AppState;
use crate::error::AppError;
use crate::services;
use crate::services::search::highlight;

/// Results per page.
const PER_PAGE: u32 = 10;
/// Longest query used, in characters; the rest is cut.
const MAX_QUERY_CHARS: usize = 200;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/search", get(search))
}

/// The query string, read leniently so a strange one still gets the themed
/// page and the public headers: the first `q` and the first `page` win, and
/// bytes that are not UTF-8 are replaced.
struct Params {
    q: Option<String>,
    page: Option<String>,
}

impl Params {
    fn parse(raw: Option<&str>) -> Self {
        // Reading into pairs never fails; invalid UTF-8 becomes U+FFFD.
        let pairs: Vec<(String, String)> =
            serde_urlencoded::from_str(raw.unwrap_or_default()).unwrap_or_default();
        let first = |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        Self {
            q: first("q"),
            page: first("page"),
        }
    }
}

async fn search(
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
    req_headers: HeaderMap,
) -> Response {
    let params = Params::parse(raw.as_deref());
    let result = render(&state, &req_headers, params).await;
    finish(&state, &req_headers, "/search", result).await
}

/// `text` in pieces for the template, matches of `query` marked.
fn marks(text: &str, query: &str) -> Vec<Value> {
    highlight(text, query)
        .into_iter()
        .map(|p| context! { text => p.text, marked => p.marked })
        .collect()
}

/// The path of results page `number` for `query`.
fn page_path(query: &str, number: u32) -> String {
    if query.is_empty() && number == 1 {
        return "/search".to_string();
    }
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
    // No `page` is the first page; one that is not a page number is not found.
    let number = match params.page.as_deref() {
        None => 1,
        Some(text) => parse_page(text).ok_or(AppError::NotFound)?,
    };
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
        posts => listed
            .items
            .iter()
            .map(|item| {
                context! {
                    title_marks => marks(&item.title, &query),
                    summary_marks => marks(item.summary_or_excerpt(), &query),
                    ..post_item(&state.cfg, &req.base, item)
                }
            })
            .collect::<Vec<_>>(),
        page => context! { number => number, total_pages => total_pages, newer_url => newer_url, older_url => older_url },
        total => listed.total,
        // Back to these results, not to the empty search page.
        color_scheme => req.color_scheme(&page_path(&query, number)),
        ..req.ctx("/search")
    };
    let html = req.render(state, "search.html", ctx).await?;
    Ok(headers::uncached(StatusCode::OK, html))
}
