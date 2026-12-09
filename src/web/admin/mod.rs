//! Admin routes. All admin paths live under `/admin`.

use axum::Router;

use crate::app::AppState;

mod assets;
pub(crate) mod dashboard;

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(dashboard::routes())
        .merge(assets::routes())
}
