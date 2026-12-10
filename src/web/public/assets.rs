//! `GET /assets/{theme}/{hash8}/{*path}`: theme files. The URL carries the
//! file's content hash, so a hit is cached forever; a wrong hash is a 404.
//!
//! Served from the active theme, else the preview theme, else the built-in
//! theme (always: a failed uploaded render falls back to it). Every theme's
//! files, the built-in one's included, get `nosniff` and a policy that
//! blocks scripts, so an SVG with a `<script>` cannot run.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use super::headers;
use crate::app::AppState;

/// `Content-Security-Policy` of every theme asset.
pub(crate) const ASSET_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'";

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/assets/{theme}/{hash}/{*path}", get(show))
}

async fn show(
    State(state): State<AppState>,
    Path((theme, hash, path)): Path<(String, String, String)>,
) -> Response {
    let themes = [
        Some(state.theme()),
        state.preview_theme(),
        Some(state.builtin_theme.clone()),
    ];
    let asset = themes
        .iter()
        .flatten()
        .filter(|t| t.name() == theme)
        .find_map(|t| t.asset(&hash, &path))
        // Shares the loaded bytes: no copy per request.
        .map(|a| (a.content_type, a.bytes.clone()));
    let Some((content_type, bytes)) = asset else {
        // An old or mistyped URL: never let a cache keep the miss.
        return headers::plain_not_found();
    };
    (
        [
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::CONTENT_TYPE, content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, ASSET_CSP),
        ],
        bytes,
    )
        .into_response()
}
