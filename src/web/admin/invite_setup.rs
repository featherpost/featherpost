//! The invite after Google: its page again when Google did not open it
//! (or the person cancelled), and the first-time setup at
//! `/admin/invite/resume` that creates the account. The routes and the
//! link pages are in `invite.rs`, whose rules (no `Referer`, never stored,
//! the sign-in rate limiter per client IP) apply here too.

use std::time::Instant;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use jiff::Timestamp;
use serde::Deserialize;

use super::form_error_key;
use super::invite::{Refusal, View, limiter_key, minutes, render};
use crate::app::AppState;
use crate::error::AppError;
use crate::security::oauth_state::{self, InviteSetup};
use crate::services::ServiceError;
use crate::services::accounts::{self, LinkKind};
use crate::web::cookies;
use crate::web::extract::{CsrfForm, CsrfToken, PeerAddr};

#[derive(Deserialize)]
pub(super) struct SetupForm {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    password_confirm: String,
}

/// The invite page for the invite `link_id` after Google, with `refusal`
/// when Google did not open it (status 403), else as it was (after a
/// cancel on Google's page); the dead-link page when it is no longer live.
pub(super) async fn after_google(
    state: &AppState,
    headers: &HeaderMap,
    csrf: &CsrfToken,
    link_id: i64,
    refusal: Option<Refusal<'_>>,
) -> Result<Response, AppError> {
    let kind = LinkKind::Invite;
    let (status, html) =
        match accounts::open_invite_by_id(&state.db, link_id, Timestamp::now()).await {
            Ok(link) => {
                let status = if refusal.is_some() {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::OK
                };
                let retry = super::google::retry_value(state, link.id);
                let view = View::AfterGoogle {
                    link: &link,
                    refusal,
                    retry,
                };
                (
                    status,
                    render(state, headers, &csrf.value, kind, view).await?,
                )
            }
            Err(ServiceError::NotFound) => (
                StatusCode::NOT_FOUND,
                render(state, headers, &csrf.value, kind, View::Dead).await?,
            ),
            Err(err) => return Err(err.into()),
        };
    Ok(csrf.attach((status, html).into_response()))
}

/// The catalog key of an invite refusal code from the services, for the
/// codes the invite page explains.
pub(super) fn refusal_key(code: &str) -> Option<&'static str> {
    match code {
        "google_wrong_account" => Some("invite.wrong_account"),
        "google_taken" => Some("invite.google_taken"),
        "invite_old" => Some("invite.old"),
        _ => None,
    }
}

/// The setup of the setup cookie, when it verifies.
fn setup_of(state: &AppState, headers: &HeaderMap) -> Option<InviteSetup> {
    let value = cookies::read(headers, cookies::INVITE_SETUP)?;
    oauth_state::verify_invite_setup(&state.preview_key, &value, Timestamp::now().as_second())
}

/// The display name proposed for the setup: Google's name, else the part
/// of the address before `@`, at most 80 characters.
fn proposed_name(setup: &InviteSetup) -> String {
    let name = setup.name.clone().unwrap_or_else(|| {
        setup
            .email
            .split('@')
            .next()
            .unwrap_or_default()
            .to_string()
    });
    name.chars().take(80).collect()
}

/// A page of the setup flow that is not the form: the lock or the dead
/// link (which also drops the setup cookie).
async fn setup_dead_end(
    state: &AppState,
    headers: &HeaderMap,
    csrf: &CsrfToken,
    locked: Option<u64>,
) -> Result<Response, AppError> {
    let kind = LinkKind::Invite;
    if let Some(minutes) = locked {
        let html = render(state, headers, &csrf.value, kind, View::Locked(minutes)).await?;
        return Ok(csrf.attach((StatusCode::TOO_MANY_REQUESTS, html).into_response()));
    }
    let html = render(state, headers, &csrf.value, kind, View::Dead).await?;
    let mut res = (StatusCode::NOT_FOUND, html).into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        cookies::clear_invite_setup_cookie(state.cfg.mode),
    );
    Ok(csrf.attach(res))
}

/// `GET /admin/invite/resume`: after the Google callback redirected with a
/// notice for an invite, that invite's page (once; the notice cookie is
/// cleared); else the first-time setup form, while the setup cookie is
/// valid and its invite live.
pub(super) async fn show_setup(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Err(remaining) = state
        .limiter
        .check(&limiter_key(&state, peer, &headers), Instant::now())
    {
        return setup_dead_end(&state, &headers, &csrf, Some(minutes(remaining))).await;
    }
    if let Some(notice) = super::google::read_notice(&state, &headers)
        && let Some(link_id) = notice.link_id
    {
        let email = notice.email.as_deref().unwrap_or_default();
        let refusal = notice
            .code
            .as_deref()
            .and_then(refusal_key)
            .map(|key| Refusal {
                key,
                google_email: email,
            });
        let mut res = after_google(&state, &headers, &csrf, link_id, refusal).await?;
        res.headers_mut().append(
            header::SET_COOKIE,
            cookies::clear_google_notice_cookie(state.cfg.mode),
        );
        return Ok(res);
    }
    let Some(setup) = setup_of(&state, &headers) else {
        return setup_dead_end(&state, &headers, &csrf, None).await;
    };
    let link = match accounts::open_invite_by_id(&state.db, setup.link_id, Timestamp::now()).await {
        Ok(link) => link,
        Err(ServiceError::NotFound) => return setup_dead_end(&state, &headers, &csrf, None).await,
        Err(err) => return Err(err.into()),
    };
    let username = accounts::suggest_username(&state.db, &setup.email).await?;
    let display_name = proposed_name(&setup);
    let view = View::Setup {
        link: &link,
        setup: &setup,
        display_name: &display_name,
        username: &username,
        error: None,
    };
    let html = render(&state, &headers, &csrf.value, LinkKind::Invite, view).await?;
    Ok(csrf.attach(html.into_response()))
}

/// `POST /admin/invite/resume`: create the account, link Google, use up the
/// invite and sign in (one transaction); then the dashboard. A form problem
/// shows the form again and keeps the cookie; only a missing or invalid
/// setup, or a dead invite, counts for the IP.
pub(super) async fn finish_setup(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<SetupForm>,
) -> Result<Response, AppError> {
    let keys = limiter_key(&state, peer, &headers);
    if let Err(remaining) = state.limiter.check(&keys, Instant::now()) {
        return setup_dead_end(&state, &headers, &csrf, Some(minutes(remaining))).await;
    }
    let Some(setup) = setup_of(&state, &headers) else {
        state.limiter.fail(&keys, Instant::now());
        return setup_dead_end(&state, &headers, &csrf, None).await;
    };
    let mode = state.cfg.mode;
    let old = cookies::read(&headers, cookies::names(mode).session);
    let now = Timestamp::now();
    let result = accounts::accept_invite(
        &state.db,
        &setup,
        &form.display_name,
        &form.username,
        &form.password,
        &form.password_confirm,
        old.as_deref(),
        now,
    )
    .await;
    let key = match result {
        Ok(session) => {
            let mut res = Redirect::to("/admin").into_response();
            let set = res.headers_mut();
            set.append(
                header::SET_COOKIE,
                cookies::session_cookie(mode, &session.token),
            );
            set.append(header::SET_COOKIE, cookies::clear_invite_setup_cookie(mode));
            return Ok(res);
        }
        Err(ServiceError::NotFound) => {
            state.limiter.fail(&keys, Instant::now());
            return setup_dead_end(&state, &headers, &csrf, None).await;
        }
        Err(ServiceError::Conflict("google_taken")) => "invite.google_taken",
        Err(err) => form_error_key(&err).ok_or(err)?,
    };
    // A typo by someone Google already vouched for is not a guess: it does
    // not count for the IP.
    let link = match accounts::open_invite_by_id(&state.db, setup.link_id, now).await {
        Ok(link) => link,
        Err(ServiceError::NotFound) => return setup_dead_end(&state, &headers, &csrf, None).await,
        Err(err) => return Err(err.into()),
    };
    let view = View::Setup {
        link: &link,
        setup: &setup,
        display_name: &form.display_name,
        username: &form.username,
        error: Some(key),
    };
    let html = render(&state, &headers, &csrf.value, LinkKind::Invite, view).await?;
    Ok(csrf.attach((StatusCode::UNPROCESSABLE_ENTITY, html).into_response()))
}
