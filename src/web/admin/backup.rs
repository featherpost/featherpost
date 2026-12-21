//! Backups by hand: connect and disconnect Google Drive (Settings ›
//! Backup), "Back up now", and the progress of a run as JSON. What the
//! pages show of the backups is in `backup_status.rs` and
//! `backup_history.rs`.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::oauth_state::{OAUTH_TTL_SECS, sign_oauth, verify_oauth};
use crate::security::tokens::constant_time_eq;
use crate::services::backup;
use crate::services::backup::connect::{self, redirect_uri};
use crate::web::cookies;
use crate::web::extract::{CsrfForm, CurrentUser};

/// Where every Drive answer goes back to.
pub(super) const SECTION: &str = "/admin/settings/backup";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/settings/backup/drive/connect",
            get(to_section).post(start),
        )
        .route(
            "/admin/settings/backup/drive/disconnect",
            get(to_section).post(disconnect),
        )
        .route("/admin/backup/run", get(progress).post(run_now))
}

/// Google's redirect back, on its own so [`super::routes`] can clear the
/// OAuth cookie outside the permission gate: every answer drops it, the
/// refused 404 included.
pub(crate) fn callback_routes() -> Router<AppState> {
    Router::new().route(connect::CALLBACK_PATH, get(callback))
}

#[derive(Deserialize)]
struct Empty {}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    /// Set by Google when the owner said no.
    error: Option<String>,
}

async fn to_section() -> Redirect {
    Redirect::to(SECTION)
}

/// Back to the section with `?error=<code>`.
fn failed(code: &str) -> Redirect {
    Redirect::to(&format!("{SECTION}?error={code}"))
}

pub(super) fn host(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::HOST).and_then(|v| v.to_str().ok())
}

fn unix_now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// `POST …/drive/connect`: send the browser to Google's consent page, with
/// the state and PKCE verifier in a signed cookie for 10 minutes.
async fn start(
    State(state): State<AppState>,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let parts = state.backup_parts();
    let Some(redirect) = redirect_uri(&parts, host(&headers)) else {
        return Ok(failed("drive_redirect").into_response());
    };
    let started = match connect::start_connect(&parts, &redirect) {
        Ok(started) => started,
        Err(err) => return Ok(failed(err.code()).into_response()),
    };
    let value = sign_oauth(
        &state.preview_key,
        &started.state,
        &started.verifier,
        unix_now() + OAUTH_TTL_SECS,
    );
    let mut res = Redirect::to(&started.url).into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        cookies::drive_oauth_cookie(state.cfg.mode, &value, OAUTH_TTL_SECS),
    );
    Ok(res)
}

/// `GET …/drive/callback`: Google's redirect back. The state must match
/// the signed cookie; the code is then traded and the connection saved.
/// Every answer goes back to the section (the cookie is cleared by the
/// layer of [`callback_routes`]); the code and tokens are never shown.
async fn callback(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let parts = state.backup_parts();
    let signed = cookies::read(&headers, cookies::DRIVE_OAUTH)
        .and_then(|value| verify_oauth(&state.preview_key, &value, unix_now()));
    let checked = match (&signed, query.state.as_deref()) {
        (Some((expected, verifier)), Some(got)) if constant_time_eq(expected, got) => {
            Some(verifier.as_str())
        }
        _ => None,
    };
    let to = match (checked, query.error.as_deref(), query.code.as_deref()) {
        (None, _, _) => failed("drive_state"),
        (Some(_), Some(_), _) => failed("drive_denied"),
        (Some(_), None, None) => failed("drive_state"),
        (Some(verifier), None, Some(code)) => match redirect_uri(&parts, host(&headers)) {
            None => failed("drive_redirect"),
            Some(redirect) => {
                let now = jiff::Timestamp::now();
                let finished = connect::connect_detached(
                    state.clone(),
                    current.user.clone(),
                    code.to_owned(),
                    verifier.to_owned(),
                    redirect,
                    now,
                )
                .await;
                match finished {
                    Ok(()) => Redirect::to(&format!("{SECTION}?saved=drive_connected")),
                    Err(backup::BackupError::NotFound) => return Err(AppError::NotFound),
                    Err(err) => {
                        tracing::warn!(code = err.code(), "Google Drive connect failed");
                        failed(err.code())
                    }
                }
            }
        },
    };
    Ok(to.into_response())
}

/// `POST …/drive/disconnect`.
async fn disconnect(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    connect::disconnect_detached(state.clone(), current.user.clone()).await?;
    Ok(Redirect::to(&format!("{SECTION}?saved=drive_disconnected")).into_response())
}

/// The pages "Back up now" may return to (its `return_to` field); any
/// other value goes back to the section. Never a URL from the form as is.
const RETURN_TO: [&str; 5] = [
    "/admin/storage",
    "/admin/storage/backups",
    SECTION,
    "/admin",
    super::site_reset::RESET_PATH,
];

#[derive(Deserialize)]
struct RunForm {
    return_to: Option<String>,
}

/// `POST /admin/backup/run`: "Back up now". The backup job runs it; the
/// page it came from says whether it started, was refused, or must wait.
async fn run_now(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<RunForm>,
) -> Result<Response, AppError> {
    let back = RETURN_TO
        .into_iter()
        .find(|page| form.return_to.as_deref() == Some(*page))
        .unwrap_or(SECTION);
    let asked = connect::request_run(&state.backup_parts(), &state.limiter, &current.user).await?;
    Ok(Redirect::to(&format!("{back}?notice={}", asked.code())).into_response())
}

/// `GET /admin/backup/run`: `{running, bytes_sent, started_at, kind}`.
async fn progress(State(state): State<AppState>) -> Result<Response, AppError> {
    let progress = connect::progress(&state.backup_parts())
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(progress).into_response())
}
