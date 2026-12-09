//! `GET /preview/{token}`: a post's newest text behind a signed, short-lived
//! link (docs/security.md §2). Mounted with the public routes only, so in
//! split mode it never answers on the admin host.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::preview;
use crate::services;
use crate::web::public;

/// Nothing runs and nothing is sent anywhere; the theme's styles and fonts,
/// images and embeds may load.
const PREVIEW_CSP: &str = "default-src 'none'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; base-uri 'none'; form-action 'none'";

pub fn routes() -> Router<AppState> {
    Router::new().route("/preview/{token}", get(show))
}

async fn show(
    State(state): State<AppState>,
    Path(token): Path<String>,
    req_headers: HeaderMap,
) -> Response {
    let mut res = match render(&state, &req_headers, &token).await {
        Ok(html) => html.into_response(),
        // Expired, tampered, unknown or trashed: the same plain 404.
        Err(err) => err.into_response(),
    };
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, nofollow"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(PREVIEW_CSP),
    );
    res
}

async fn render(
    state: &AppState,
    req_headers: &HeaderMap,
    token: &str,
) -> Result<Html<String>, AppError> {
    let now = jiff::Timestamp::now();
    let id =
        preview::verify(&state.preview_key, token, now.as_second()).ok_or(AppError::NotFound)?;
    let post = services::posts::preview(&state.db, id, now)
        .await
        .map_err(|err| match err {
            services::ServiceError::Internal(err) => AppError::Internal(err),
            _ => AppError::NotFound,
        })?;
    Ok(Html(
        public::render_preview(state, req_headers, post).await?,
    ))
}
