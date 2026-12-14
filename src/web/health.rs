//! Liveness endpoint used by Docker health checks and monitoring.

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::app::AppState;
use crate::config::Site;
use crate::services::health;

/// `200 {"status": "ok"}` when [`health::check`] passes (the database
/// answers, the data disk takes a write); `503 {"status": "error",
/// "reason": …}` otherwise. The
/// version is only told on the admin host (and the one host of `single`
/// and `local` mode), not to every visitor of the blog.
pub async fn healthz(State(state): State<AppState>, req: Request) -> (StatusCode, Json<Value>) {
    let host = crate::app::request_host(&req);
    let site = state.cfg.classify(host.as_deref());
    let mut body = match health::check(&state.db, state.cfg.tmp_dir()).await {
        Ok(()) => json!({ "status": "ok" }),
        Err(problem) => json!({ "status": "error", "reason": problem.as_str() }),
    };
    if matches!(site, Site::Admin | Site::Combined) {
        body["version"] = json!(env!("CARGO_PKG_VERSION"));
    }
    let status = if body["status"] == "ok" {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(body))
}
