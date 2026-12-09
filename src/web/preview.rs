//! `GET /preview/{token}`: a post's newest text behind a signed, short-lived
//! link (docs/security.md §2). Mounted with the public routes only, so in
//! split mode it never answers on the admin host.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::preview;
use crate::services;
use crate::web::{escape, page};

/// Nothing runs and nothing is sent anywhere; images and embeds may load.
const PREVIEW_CSP: &str = "default-src 'none'; img-src https: http: data:; style-src 'unsafe-inline'; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; base-uri 'none'; form-action 'none'";

pub fn routes() -> Router<AppState> {
    Router::new().route("/preview/{token}", get(show))
}

async fn show(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let mut res = match render(&state, &token).await {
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

async fn render(state: &AppState, token: &str) -> Result<Html<String>, AppError> {
    let now = jiff::Timestamp::now().as_second();
    let id = preview::verify(&state.preview_key, token, now).ok_or(AppError::NotFound)?;
    let post = services::posts::preview(&state.db, id)
        .await
        .map_err(|err| match err {
            services::ServiceError::Internal(err) => AppError::Internal(err),
            _ => AppError::NotFound,
        })?;
    let title = escape(&post.title);
    // `body_html` is sanitised by `render::doc`: the only raw HTML allowed.
    let body = format!(
        "<p role=\"note\" style=\"padding:.5em 1em;background:#15171c;color:#fff\">\
         Preview — not published</p>\n<h1>{title}</h1>\n<article>\n{}\n</article>",
        post.body_html
    );
    Ok(Html(page(&title, &body)))
}
