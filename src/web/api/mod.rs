//! The JSON API. Every endpoint lives under `/api/v1/` (docs/api.md §6).

use axum::Router;
use axum::middleware::from_fn;

use crate::app::AppState;
use crate::web::middleware::{no_store, require_same_origin};

pub(crate) mod v1;

/// The API routes, with the same cache and same-origin rules as the admin.
pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .nest("/api/v1", v1::routes(state))
        .layer(from_fn(no_store))
        .layer(from_fn(require_same_origin))
}
