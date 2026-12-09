//! `GET /assets/{theme}/{hash8}/{*path}`: theme files. The URL carries the
//! file's content hash, so a hit is cached forever; a wrong hash is a 404.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/assets/{theme}/{hash}/{*path}", get(show))
}

async fn show(
    State(state): State<AppState>,
    Path((theme, hash, path)): Path<(String, String, String)>,
) -> Result<Response, AppError> {
    if theme != state.theme.name() {
        return Err(AppError::NotFound);
    }
    let asset = state.theme.asset(&hash, &path).ok_or(AppError::NotFound)?;
    Ok((
        [
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::CONTENT_TYPE, asset.content_type),
        ],
        asset.bytes.to_vec(),
    )
        .into_response())
}
