//! `GET /metrics` in the Prometheus text format, served only on
//! `METRICS_ADDR` (a separate listener, off by default), never on the
//! blog's own hosts: it is for a monitoring system on the same machine or
//! network, and needs no session.

use std::fmt::Write as _;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::app::AppState;
use crate::services;

static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Answers by status class: 1xx..5xx (index 0..4).
static RESPONSES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Count every answer of the blog's router by status class.
pub(crate) async fn count_responses(req: Request, next: Next) -> Response {
    LazyLock::force(&STARTED);
    let res = next.run(req).await;
    let class = usize::from(res.status().as_u16() / 100).clamp(1, 5) - 1;
    RESPONSES[class].fetch_add(1, Ordering::Relaxed);
    res
}

/// The router of the metrics listener.
pub fn router(state: AppState) -> Router {
    // Built at start-up: uptime counts from here.
    LazyLock::force(&STARTED);
    Router::new()
        .route("/metrics", get(metrics))
        .with_state(state)
}

async fn metrics(State(state): State<AppState>) -> Response {
    let counts = match services::metrics::counts(&state.db).await {
        Ok(counts) => counts,
        Err(err) => {
            tracing::error!(error = %err, "metrics: cannot read the database");
            return (StatusCode::SERVICE_UNAVAILABLE, "database unavailable\n").into_response();
        }
    };
    let snapshot = services::storage::cached(&state.storage_parts()).await;
    let mut out = format!(
        "# HELP featherpost_info The running server (always 1).\n\
         # TYPE featherpost_info gauge\n\
         featherpost_info{{version=\"{}\"}} 1\n",
        env!("CARGO_PKG_VERSION")
    );
    let mut gauge = |name: &str, help: &str, value: String| {
        // Writing to a String cannot fail.
        let _ = write!(
            out,
            "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}\n"
        );
    };
    gauge(
        "featherpost_uptime_seconds",
        "Seconds since the server started.",
        STARTED.elapsed().as_secs().to_string(),
    );
    gauge(
        "featherpost_page_cache_bytes",
        "Bytes of rendered public pages in memory.",
        state.pages.bytes().to_string(),
    );
    gauge(
        "featherpost_notification_deliveries_pending",
        "Email and Telegram messages waiting to be sent.",
        counts.pending_deliveries.to_string(),
    );
    gauge(
        "featherpost_media_pending",
        "Images waiting for the media job.",
        counts.pending_media.to_string(),
    );
    if let Some(at) = counts.last_backup_success {
        gauge(
            "featherpost_last_backup_success_timestamp_seconds",
            "When the newest successful backup ended (unix time).",
            at.to_string(),
        );
    }
    if let Some(snap) = snapshot {
        gauge(
            "featherpost_disk_total_bytes",
            "Size of the data disk at the last measurement.",
            snap.disk.total.to_string(),
        );
        gauge(
            "featherpost_disk_free_bytes",
            "Free space on the data disk at the last measurement.",
            snap.disk.free.to_string(),
        );
    }
    out.push_str(
        "# HELP featherpost_http_responses_total Answers of the blog, by status class.\n\
         # TYPE featherpost_http_responses_total counter\n",
    );
    for (i, count) in RESPONSES.iter().enumerate() {
        // Writing to a String cannot fail.
        let _ = writeln!(
            out,
            "featherpost_http_responses_total{{class=\"{}xx\"}} {}",
            i + 1,
            count.load(Ordering::Relaxed)
        );
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        out,
    )
        .into_response()
}
