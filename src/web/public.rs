//! Public blog routes.

use axum::Router;
use axum::extract::State;
use axum::response::Html;
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;
use crate::services;
use crate::web::{escape, page};

pub fn routes() -> Router<AppState> {
    Router::new().route("/", get(index))
}

async fn index(State(state): State<AppState>) -> Result<Html<String>, AppError> {
    let title = escape(&services::settings::site_title(&state.db).await?);
    Ok(Html(page(
        &title,
        &format!("<h1>{title}</h1>\n<p>Featherpost is running. Posts will appear here.</p>"),
    )))
}
