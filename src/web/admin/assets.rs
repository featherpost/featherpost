//! Embedded admin assets (CSS, fonts). A URL carrying the asset's content
//! hash (`?v=`) is cached forever; any other URL must be revalidated.

use axum::Router;
use axum::extract::{Path, Query};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::admin::asset;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/assets/{*path}", get(show_asset))
}

#[derive(Deserialize)]
struct AssetQuery {
    v: Option<String>,
}

async fn show_asset(
    Path(path): Path<String>,
    Query(query): Query<AssetQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let found = asset(&path).ok_or(AppError::NotFound)?;
    let version = found.version_hex();
    let etag = format!("\"{version}\"");
    let cache_control = if query.v.as_deref() == Some(version.as_str()) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|tag| tag.trim() == etag));
    let cache_headers = [
        (header::CACHE_CONTROL, cache_control.to_string()),
        (header::ETAG, etag),
    ];
    if not_modified {
        return Ok((StatusCode::NOT_MODIFIED, cache_headers).into_response());
    }
    Ok((
        cache_headers,
        [(header::CONTENT_TYPE, found.content_type)],
        found.bytes.to_vec(),
    )
        .into_response())
}
