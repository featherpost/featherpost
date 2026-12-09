//! Admin dashboard.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{Html, Redirect};
use axum::routing::get;
use axum::{Extension, Router};

use crate::app::AppState;
use crate::error::AppError;
use crate::web::extract::CurrentUser;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin", get(show_dashboard))
}

/// On the dedicated admin host, `/` sends people to the dashboard.
pub async fn redirect_to_admin() -> Redirect {
    Redirect::to("/admin")
}

async fn show_dashboard(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    let page = super::Page {
        template: "dashboard.html",
        active: "dashboard",
        user: Some(&current),
        csrf: None,
        extra: minijinja::Value::UNDEFINED,
    };
    super::render_page(&state, &headers, page)
}
