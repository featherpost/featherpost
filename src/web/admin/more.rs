//! "More" page: the sections that do not fit in the mobile tab bar.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Html;
use axum::routing::get;
use axum::{Extension, Router};

use crate::app::AppState;
use crate::error::AppError;
use crate::web::extract::CurrentUser;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/more", get(show_more))
}

async fn show_more(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    let page = super::Page {
        template: "more.html",
        active: "more",
        user: Some(&current),
        csrf: None,
        extra: minijinja::Value::UNDEFINED,
    };
    super::render_page(&state, &headers, page)
}
