//! `GET /preview/{token}`: a post's newest text behind a signed, short-lived
//! link (docs/security.md §2). `GET /preview/theme/{token}` and
//! `GET /preview/theme/exit` start and end a theme preview (the cookie is
//! read by `public::theme_preview`). Mounted with the public routes only,
//! so in split mode they never answer on the admin host.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::preview;
use crate::services;
use crate::web::cookies;
use crate::web::frame;
use crate::web::public::theme_preview::{self, Resolved};
use crate::web::public::{self, Framed};

/// Nothing runs and nothing is sent anywhere; the theme's styles and fonts,
/// images and embeds may load.
const PREVIEW_CSP: &str = "default-src 'none'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; base-uri 'none'; form-action 'none'";

pub fn routes() -> Router<AppState> {
    // The static `exit` segment wins over `{token}` (axum matches static
    // segments first), and both over `/preview/{token}`.
    Router::new()
        .route("/preview/{token}", get(show))
        .route("/preview/theme/exit", get(exit_theme))
        .route("/preview/theme/{token}", get(start_theme))
}

/// The public link that starts a preview of the installed theme `key`
/// (`default` or `name@version`), valid for 30 minutes:
/// `https://{PUBLIC_HOST}/preview/theme/{token}` in split mode, a path on
/// the same host otherwise (like post preview links).
pub fn theme_preview_url(state: &AppState, key: &str) -> String {
    let expires_at = jiff::Timestamp::now().as_second() + preview::PREVIEW_TTL_SECS;
    let token = preview::sign_theme(&state.preview_key, key, expires_at);
    format!(
        "{}/preview/theme/{token}",
        crate::web::admin::public_base(state)
    )
}

/// `GET /preview/theme/{token}`: keep the token in the preview cookie for
/// what remains of its life and go to the home page. A token that is
/// invalid, expired or names a theme that is not installed or does not
/// load gets a plain 404.
async fn start_theme(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let mut res = match theme_preview::resolve(&state, &token).await {
        Ok(Resolved::Theme { expires_at, .. }) => {
            let max_age = expires_at - jiff::Timestamp::now().as_second();
            let mut res = Redirect::to("/").into_response();
            res.headers_mut().append(
                header::SET_COOKIE,
                cookies::theme_preview_cookie(state.cfg.mode, &token, max_age),
            );
            res
        }
        Ok(Resolved::Invalid) => AppError::NotFound.into_response(),
        Err(err) => AppError::from(err).into_response(),
    };
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // The token is in the URL: do not pass it on.
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

/// `GET /preview/theme/exit`: end the theme preview and go to the home page.
async fn exit_theme(State(state): State<AppState>) -> Response {
    let mut res = Redirect::to("/").into_response();
    let headers = res.headers_mut();
    headers.append(
        header::SET_COOKIE,
        cookies::clear_theme_preview_cookie(state.cfg.mode),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn show(
    State(state): State<AppState>,
    Path(token): Path<String>,
    req_headers: HeaderMap,
) -> Response {
    let (mut res, csp) = match render(&state, &req_headers, &token).await {
        Ok((html, framed)) => (html.into_response(), preview_csp(&state, &framed)),
        // Expired, tampered, unknown or trashed: the same plain 404.
        Err(err) => (err.into_response(), PREVIEW_CSP.to_string()),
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
        HeaderValue::from_str(&csp).unwrap_or_else(|_| HeaderValue::from_static(PREVIEW_CSP)),
    );
    res
}

/// The preview policy; a preview of an HTML post may also frame the pages
/// origin and, when embedded, run the height listener.
fn preview_csp(state: &AppState, framed: &Framed) -> String {
    let script = match framed {
        Framed::Nothing => return PREVIEW_CSP.to_string(),
        Framed::WithListener => Some(frame::listener_hash()),
        Framed::Bare => None,
    };
    frame::extend_csp(PREVIEW_CSP, &frame::frame_source(&state.cfg), script)
}

async fn render(
    state: &AppState,
    req_headers: &HeaderMap,
    token: &str,
) -> Result<(Html<String>, Framed), AppError> {
    let now = jiff::Timestamp::now();
    let id =
        preview::verify(&state.preview_key, token, now.as_second()).ok_or(AppError::NotFound)?;
    let post = services::posts::preview(&state.db, id, now)
        .await
        .map_err(|err| match err {
            services::ServiceError::Internal(err) => AppError::Internal(err),
            _ => AppError::NotFound,
        })?;
    let (html, framed) = public::render_preview(state, req_headers, post).await?;
    Ok((Html(html), framed))
}
