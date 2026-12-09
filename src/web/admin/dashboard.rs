//! Admin dashboard.

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{Html, Redirect};
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin", get(show_dashboard))
}

/// On the dedicated admin host, `/` sends people to the dashboard.
pub async fn redirect_to_admin() -> Redirect {
    Redirect::to("/admin")
}

async fn show_dashboard(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    super::render_page(&state, &headers, "dashboard.html", "dashboard")
}
