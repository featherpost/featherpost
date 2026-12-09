//! The JSON API. Every endpoint lives under `/api/v1/` (docs/api.md §6).

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::web::api::v1::ApiError;
use crate::web::middleware::{no_store, require_same_origin};

pub(crate) mod v1;

/// The API routes, with the same cache and same-origin rules as the admin.
pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .nest("/api/v1", v1::routes(state))
        .layer(from_fn(no_store))
        .layer(from_fn(require_same_origin))
        .layer(from_fn(json_forbidden))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("api-version"),
            HeaderValue::from_static("1"),
        ))
}

/// The shared same-origin check answers 403 in plain text; the API answers JSON.
async fn json_forbidden(req: Request, next: Next) -> Response {
    let res = next.run(req).await;
    let plain = res
        .headers()
        .get("content-type")
        .is_none_or(|v| v.as_bytes().starts_with(b"text/plain"));
    if res.status() == StatusCode::FORBIDDEN && plain {
        return ApiError::csrf().into_response();
    }
    res
}
