//! `GET /assets/{theme}/{hash8}/{*path}`: theme files. The URL carries the
//! file's content hash, so a hit is cached forever; a wrong hash is a 404.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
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
) -> Response {
    let asset = (theme == state.theme.name())
        .then(|| state.theme.asset(&hash, &path))
        .flatten();
    let Some(asset) = asset else {
        // An old or mistyped URL: never let a cache keep the miss.
        let mut res = AppError::NotFound.into_response();
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return res;
    };
    (
        [
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::CONTENT_TYPE, asset.content_type),
        ],
        // Shares the loaded bytes: no copy per request.
        asset.bytes.clone(),
    )
        .into_response()
}
