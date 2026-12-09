//! "More" page: the sections that do not fit in the mobile tab bar.

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Html;
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/more", get(show_more))
}

async fn show_more(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    super::render_page(&state, &headers, "more.html", "more")
}
