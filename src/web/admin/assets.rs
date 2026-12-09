//! Embedded admin assets (CSS, fonts), cached forever: URLs carry a content hash.

use axum::Router;
use axum::extract::Path;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::admin::asset;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/assets/{*path}", get(show_asset))
}

async fn show_asset(Path(path): Path<String>) -> Result<impl IntoResponse, AppError> {
    let found = asset(&path).ok_or(AppError::NotFound)?;
    Ok((
        [
            (header::CONTENT_TYPE, found.content_type),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        found.bytes,
    ))
}
