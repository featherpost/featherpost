//! Public blog routes.

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;

use crate::app::AppState;
use crate::web::{escape, page};

pub fn routes() -> Router<AppState> {
    Router::new().route("/", get(index))
}

async fn index(State(state): State<AppState>) -> Response {
    let title: Result<Option<String>, _> = sqlx::query_scalar(
        "SELECT json_extract(value, '$') FROM settings WHERE key = 'site_title'",
    )
    .fetch_optional(&state.db.read)
    .await;
    match title {
        Ok(title) => {
            let title = escape(title.as_deref().unwrap_or("Featherpost"));
            Html(page(
                &title,
                &format!(
                    "<h1>{title}</h1>\n<p>Featherpost is running. Posts will appear here.</p>"
                ),
            ))
            .into_response()
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to load site title");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
