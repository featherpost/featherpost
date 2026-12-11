//! `GET /fonts/{file}` and `GET /fonts/fonts.css`: the blog's fonts, on the
//! public host and the admin host (the admin previews them under its
//! same-origin policy). Same cache scheme as the admin assets: a URL
//! carrying the current version (`?v=`) is cached forever, any other URL
//! must be revalidated against the `ETag`.

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::fonts;
use crate::web::public::headers::plain_not_found;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/fonts/fonts.css", get(stylesheet))
        .route("/fonts/{file}", get(show))
}

#[derive(Deserialize)]
struct VersionQuery {
    v: Option<String>,
}

/// The response for content with `version`: `304` when the request's
/// `If-None-Match` has it, else the body.
fn respond(
    headers: &HeaderMap,
    query: &VersionQuery,
    version: &str,
    content_type: &'static str,
    body: impl FnOnce() -> Vec<u8>,
) -> Response {
    let etag = format!("\"{version}\"");
    let cache_control = if query.v.as_deref() == Some(version) {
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
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
    ];
    if not_modified {
        return (StatusCode::NOT_MODIFIED, cache_headers).into_response();
    }
    (
        cache_headers,
        [(header::CONTENT_TYPE, content_type)],
        body(),
    )
        .into_response()
}

async fn stylesheet(
    State(state): State<AppState>,
    Query(query): Query<VersionQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let choice = crate::services::fonts::choice(&state.db).await?;
    Ok(respond(
        &headers,
        &query,
        &choice.hash(),
        "text/css; charset=utf-8",
        || fonts::stylesheet(&choice).into_bytes(),
    ))
}

async fn show(
    Path(file): Path<String>,
    Query(query): Query<VersionQuery>,
    headers: HeaderMap,
) -> Response {
    let version = format!("{:016x}", fonts::catalog_version());
    if let Some(id) = file
        .strip_prefix("OFL-")
        .and_then(|rest| rest.strip_suffix(".txt"))
        && let Some(text) = fonts::license(id)
    {
        return respond(
            &headers,
            &query,
            &version,
            "text/plain; charset=utf-8",
            || text.as_bytes().to_vec(),
        );
    }
    match fonts::file(&file) {
        Some(face) => respond(&headers, &query, &version, "font/woff2", || {
            face.bytes.to_vec()
        }),
        None => plain_not_found(),
    }
}
