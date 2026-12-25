//! The public 404: the theme's page for an unknown blog path, a plain one
//! for unknown admin, API and preview paths.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use minijinja::context;

use super::{Request, headers};
use crate::app::AppState;
use crate::error::AppError;

/// Turn a handler result into the response: a missing page renders the
/// theme's 404, other errors the plain error page.
pub(super) async fn finish(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
    result: Result<Response, AppError>,
) -> Response {
    match result {
        Ok(res) => res,
        Err(AppError::NotFound) => not_found(state, headers, path).await,
        Err(err) => err.into_response(),
    }
}

/// The theme's 404 page (`no-store`, never cached).
async fn not_found(state: &AppState, headers: &HeaderMap, path: &str) -> Response {
    let render = async {
        let req = Request::load(state, headers).await?;
        let ctx = context! {
            // Every 404 is the same page, so a draft cannot be told from a
            // missing page: the light/dark button leads home, not back here.
            color_scheme => req.color_scheme("/"),
            ..req.ctx(path)
        };
        req.render(state, "404.html", ctx).await
    };
    match render.await {
        Ok(html) => headers::uncached(StatusCode::NOT_FOUND, html),
        Err(err) => err.into_response(),
    }
}

/// Unknown paths. In single and local mode this router also sees unknown
/// admin, API and preview paths: they get a plain 404, not a themed page
/// with the public headers.
pub(super) async fn fallback(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let path = uri.path();
    let private = ["/admin", "/api", "/preview"]
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")));
    if private {
        return headers::plain_not_found();
    }
    not_found(&state, &headers, path).await
}
