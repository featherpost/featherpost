//! Liveness endpoint used by Docker health checks and monitoring.

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::app::AppState;
use crate::config::Site;

/// `200 {"status": "ok"}` when the database answers and the data disk
/// takes a write; `503 {"status": "error", "reason": …}` otherwise. The
/// version is only told on the admin host (and the one host of `single`
/// and `local` mode), not to every visitor of the blog.
pub async fn healthz(State(state): State<AppState>, req: Request) -> (StatusCode, Json<Value>) {
    let host = crate::app::request_host(&req);
    let site = state.cfg.classify(host.as_deref());
    let mut body = match check(&state).await {
        Ok(()) => json!({ "status": "ok" }),
        Err(reason) => json!({ "status": "error", "reason": reason }),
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

async fn check(state: &AppState) -> Result<(), &'static str> {
    if let Err(err) = state.db.ping().await {
        tracing::error!(error = %err, "health check: database unavailable");
        return Err("database");
    }
    let dir = state.cfg.tmp_dir();
    let probe = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        let file = dir.join(".healthz");
        std::fs::write(&file, b"ok")?;
        std::fs::remove_file(&file)
    })
    .await;
    match probe {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => {
            tracing::error!(error = %err, "health check: the data disk takes no write");
            Err("disk")
        }
        Err(err) => {
            tracing::error!(error = %err, "health check: the disk probe stopped");
            Err("disk")
        }
    }
}
