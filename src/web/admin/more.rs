//! "More" page: the sections that do not fit in the mobile tab bar.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};

use crate::app::AppState;
use crate::error::AppError;
use crate::web::extract::{CsrfToken, CurrentUser};

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/more", get(show_more))
}

async fn show_more(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let page = super::Page {
        template: "more.html",
        active: "more",
        user: Some(&current),
        csrf: Some(&csrf.value),
        extra: minijinja::Value::UNDEFINED,
    };
    let html = super::render_page(&state, &headers, page).await?;
    Ok(csrf.attach(html.into_response()))
}
