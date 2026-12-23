//! The Google callback: the one address every flow (sign-in, invite,
//! Settings link) comes back to, and what each purpose does with the
//! confirmed Google account. Starting a flow, and the rules about the flow
//! cookie and the rate limiter, are in `google.rs`.

use std::time::Instant;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use jiff::Timestamp;
use serde::Deserialize;

use super::google::{SIGNIN_CALLBACK_PATH, failure_page, host, locked_page, unix_now};
use crate::app::AppState;
use crate::error::AppError;
use crate::security::oauth_state::{
    self, FlowPurpose, GOOGLE_NOTICE_TTL_SECS, GoogleFlow, GoogleNotice, INVITE_SETUP_TTL_SECS,
};
use crate::security::rate_limit::ip_key;
use crate::security::tokens::constant_time_eq;
use crate::services::google::{self, IdClaims};
use crate::services::{self, ServiceError, accounts, user_identities};
use crate::web::client_ip::client_ip;
use crate::web::cookies;
use crate::web::extract::PeerAddr;

#[derive(Deserialize)]
pub(super) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    /// Set by Google when the person said no (`access_denied`) or the
    /// request was refused.
    error: Option<String>,
}

/// What one callback request needs to answer.
struct Callback<'a> {
    state: &'a AppState,
    headers: &'a HeaderMap,
    keys: [String; 1],
}

impl Callback<'_> {
    /// A refusal after the flow verified: counted for the IP, then the
    /// generic page (status 400).
    async fn refuse(&self) -> Result<Response, AppError> {
        self.fail();
        self.generic_page().await
    }

    /// The generic page (status 400), counting nothing.
    async fn generic_page(&self) -> Result<Response, AppError> {
        failure_page(
            self.state,
            self.headers,
            StatusCode::BAD_REQUEST,
            "google.error_hint",
        )
        .await
    }

    fn fail(&self) {
        self.state.limiter.fail(&self.keys, Instant::now());
    }

    fn succeed(&self) {
        self.state.limiter.succeed(&self.keys);
    }
}

/// `GET /admin/auth/google/callback`: Google's redirect back. The flow
/// cookie must verify and its `state` match; the code is then traded for
/// the ID token and the flow's purpose decides the rest. A missing, forged
/// or expired cookie and a `state` that is not the cookie's get the
/// generic page without counting: any site can send a browser here, and a
/// count would let it lock the visitor's IP out of every sign-in.
pub(super) async fn callback(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    Query(query): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let cb = Callback {
        state: &state,
        headers: &headers,
        keys: [ip_key(client_ip(
            state.cfg.mode,
            &state.cfg.trusted_proxies,
            peer,
            &headers,
        ))],
    };
    if state.limiter.check(&cb.keys, Instant::now()).is_err() {
        return locked_page(&state, &headers).await;
    }
    let flow = cookies::read(&headers, cookies::GOOGLE_FLOW)
        .and_then(|value| oauth_state::verify_google_flow(&state.preview_key, &value, unix_now()))
        .filter(|flow| {
            query
                .state
                .as_deref()
                .is_some_and(|got| constant_time_eq(&flow.state, got))
        });
    let Some(flow) = flow else {
        return cb.generic_page().await;
    };
    match (query.error.as_deref(), query.code) {
        (Some("access_denied"), _) => return cancelled(&cb, &flow.purpose).await,
        (None, Some(code)) => {
            let Some(claims) = exchange(&state, &headers, &flow, code).await? else {
                return cb.refuse().await;
            };
            match flow.purpose {
                FlowPurpose::SignIn { next } => sign_in(&cb, &claims, &next).await,
                FlowPurpose::Invite { link_id } => invite(&cb, &claims, link_id).await,
                FlowPurpose::Link { user_id } => link(&cb, &claims, user_id).await,
            }
        }
        _ => cb.refuse().await,
    }
}

/// The sign-in page, with `next` when it is not the dashboard.
fn login_location(next: &str) -> String {
    if next == "/admin" {
        return "/admin/login".to_string();
    }
    let next: String = url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
    format!("/admin/login?next={next}")
}

/// Where the invite page is shown again after Google: the callback knows
/// the invite's row, not its token, so the notice names the row.
const INVITE_AGAIN: &str = "/admin/invite/resume";

/// A redirect to `to` with the Google notice cookie, so that nothing is
/// shown at the callback's address (which holds `code` and `state`).
fn with_notice(
    state: &AppState,
    to: &str,
    code: Option<&str>,
    email: Option<&str>,
    link_id: Option<i64>,
) -> Response {
    let notice = GoogleNotice {
        code: code.map(str::to_string),
        email: email.map(str::to_string),
        link_id,
        expires_at: unix_now() + GOOGLE_NOTICE_TTL_SECS,
    };
    let value = oauth_state::sign_google_notice(&state.preview_key, &notice);
    let mut res = Redirect::to(to).into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        cookies::google_notice_cookie(state.cfg.mode, &value, GOOGLE_NOTICE_TTL_SECS),
    );
    res
}

/// The person pressed Cancel on Google's page: back where they started,
/// without an error.
async fn cancelled(cb: &Callback<'_>, purpose: &FlowPurpose) -> Result<Response, AppError> {
    let to = match purpose {
        FlowPurpose::SignIn { next } => login_location(next),
        FlowPurpose::Link { .. } => "/admin/settings/account".to_string(),
        // The invite page again, its button restarting the flow.
        FlowPurpose::Invite { link_id } => {
            return Ok(with_notice(
                cb.state,
                INVITE_AGAIN,
                None,
                None,
                Some(*link_id),
            ));
        }
    };
    Ok(Redirect::to(&to).into_response())
}

/// Trade `code` for the claims of the ID token (off the async workers).
/// `None` when Google could not be reached or its answer was refused.
async fn exchange(
    state: &AppState,
    headers: &HeaderMap,
    flow: &GoogleFlow,
    code: String,
) -> Result<Option<IdClaims>, AppError> {
    let client = state.cfg.google.clone();
    let redirect = google::redirect_uri(&state.cfg, host(headers), SIGNIN_CALLBACK_PATH);
    let (Some(client), Some(redirect)) = (client, redirect) else {
        return Ok(None);
    };
    let ep = state.google_endpoints.clone();
    let (verifier, nonce) = (flow.verifier.clone(), flow.nonce.clone());
    let now = unix_now();
    let result = tokio::task::spawn_blocking(move || {
        google::exchange_for_claims(&ep, &client, &code, &verifier, &redirect, &nonce, now)
    })
    .await
    .map_err(|err| AppError::Internal(err.into()))?;
    match result {
        Ok(claims) => Ok(Some(claims)),
        Err(err) => {
            // The code only: the text of a transport error is not needed.
            tracing::warn!(code = err.code(), "Google sign-in failed");
            Ok(None)
        }
    }
}

/// Sign in the account linked to the Google account; else back to the
/// sign-in page, which says why (unlinked, with the Google address; or
/// locked).
async fn sign_in(cb: &Callback<'_>, claims: &IdClaims, next: &str) -> Result<Response, AppError> {
    let state = cb.state;
    let old = cookies::read(cb.headers, cookies::names(state.cfg.mode).session);
    let result =
        user_identities::sign_in(&state.db, claims, old.as_deref(), Timestamp::now()).await;
    let (code, email) = match result {
        Ok(session) => {
            cb.succeed();
            let next = super::auth::safe_next(Some(next));
            return Ok((
                [(
                    header::SET_COOKIE,
                    cookies::session_cookie(state.cfg.mode, &session.token),
                )],
                Redirect::to(next),
            )
                .into_response());
        }
        Err(ServiceError::Conflict("google_unlinked")) => {
            ("google_unlinked", Some(claims.email.as_str()))
        }
        Err(ServiceError::Conflict("disabled")) => ("disabled", None),
        Err(err) => return Err(err.into()),
    };
    cb.fail();
    let to = login_location(super::auth::safe_next(Some(next)));
    Ok(with_notice(state, &to, Some(code), email, None))
}

/// Step 1 of accepting an invite: the Google address is the invite's and
/// the Google account is free. Then the setup cookie and the setup form
/// (wiping no failures, as the invite pages do); else the invite page
/// again, with the reason.
async fn invite(cb: &Callback<'_>, claims: &IdClaims, link_id: i64) -> Result<Response, AppError> {
    let state = cb.state;
    match accounts::check_invite_google(&state.db, link_id, claims, Timestamp::now()).await {
        Ok(setup) => {
            let value = oauth_state::sign_invite_setup(&state.preview_key, &setup);
            let mut res = Redirect::to("/admin/invite/resume").into_response();
            res.headers_mut().append(
                header::SET_COOKIE,
                cookies::invite_setup_cookie(state.cfg.mode, &value, INVITE_SETUP_TTL_SECS),
            );
            Ok(res)
        }
        // A dead invite: its page says so.
        Err(ServiceError::NotFound) => {
            cb.fail();
            Ok(with_notice(state, INVITE_AGAIN, None, None, Some(link_id)))
        }
        Err(ServiceError::Conflict(code)) if super::invite_setup::refusal_key(code).is_some() => {
            cb.fail();
            Ok(with_notice(
                state,
                INVITE_AGAIN,
                Some(code),
                Some(&claims.email),
                Some(link_id),
            ))
        }
        Err(ServiceError::Conflict(_)) => cb.refuse().await,
        Err(err) => Err(err.into()),
    }
}

/// Link the Google account to the account that started the flow, which
/// must still be the one signed in.
async fn link(cb: &Callback<'_>, claims: &IdClaims, user_id: i64) -> Result<Response, AppError> {
    let state = cb.state;
    let current = match cookies::read(cb.headers, cookies::names(state.cfg.mode).session) {
        Some(token) => services::auth::current_user(&state.db, &token).await?,
        None => None,
    };
    let Some(user) = current.filter(|u| u.id == user_id) else {
        return cb.refuse().await;
    };
    let to = match user_identities::link(&state.db, &user, claims, Timestamp::now()).await {
        Ok(()) => {
            cb.succeed();
            "/admin/settings/account?saved=google_linked".to_string()
        }
        Err(ServiceError::Conflict(code)) => {
            cb.fail();
            format!("/admin/settings/account?error={code}")
        }
        Err(err) => return Err(err.into()),
    };
    Ok(Redirect::to(&to).into_response())
}
