//! Google sign-in: starting a flow (sign-in page, invite, Settings link),
//! restarting an invite's flow with Google's account chooser, and the one
//! callback all three come back to.
//!
//! A flow lives in a signed cookie scoped to `/admin/auth/google`
//! ([`crate::security::oauth_state::GoogleFlow`]): its purpose, the `state`,
//! the nonce and the PKCE verifier; never an invite token. Every start and
//! the callback check the sign-in rate limiter per client IP: a locked IP
//! is refused before Google is asked anything. The callback counts a
//! refusal as a failure only once the flow cookie verified and its `state`
//! matched, so a link on another site (which has no flow cookie) cannot
//! lock anyone out; a sign-in or a link clears the failures, Google
//! confirming an invite wipes nothing. The code, the ID token and the verifier are never
//! logged or shown.

use std::time::Instant;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use jiff::Timestamp;
use minijinja::context;
use serde::Deserialize;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::oauth_state::{
    self, FlowPurpose, GoogleFlow, INVITE_SETUP_TTL_SECS, OAUTH_TTL_SECS,
};
use crate::security::rate_limit::ip_key;
use crate::security::tokens::constant_time_eq;
use crate::services::google::{self, IdClaims};
use crate::services::{self, ServiceError, accounts, user_identities};
use crate::web::client_ip::client_ip;
use crate::web::cookies;
use crate::web::extract::{CsrfForm, CsrfToken, PeerAddr};

use super::{Page, render_page};

/// Where Google sends the browser back, for every purpose.
pub(crate) const SIGNIN_CALLBACK_PATH: &str = "/admin/auth/google/callback";

/// The routes open to everyone: the sign-in start, the invite restart and
/// the callback.
pub(crate) fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/admin/auth/google", get(to_login).post(start_sign_in))
        .route(
            "/admin/auth/google/invite",
            get(to_login).post(restart_invite),
        )
        .route(
            SIGNIN_CALLBACK_PATH,
            // Every answer drops the flow: it is used once.
            get(callback).layer(SetResponseHeaderLayer::appending(
                header::SET_COOKIE,
                cookies::clear_google_flow_cookie(state.cfg.mode),
            )),
        )
        // The callback's address carries the code: never sent elsewhere.
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        ))
        // Its pages may name a Google address or carry a retry value.
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
}

async fn to_login() -> Redirect {
    Redirect::to("/admin/login")
}

fn host(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::HOST).and_then(|v| v.to_str().ok())
}

fn unix_now() -> i64 {
    Timestamp::now().as_second()
}

/// Whether Google sign-in can be offered on this request's host: the
/// client is configured and Google can come back to this host.
pub(super) fn available(state: &AppState, headers: &HeaderMap) -> bool {
    unavailable(state, headers).is_none()
}

/// Why Google sign-in cannot be offered on this request's host, as the
/// screens explain it: `"config"` (no client, or no host to come back to)
/// or `"https"` (`local` mode opened on a host that is not loopback);
/// `None` when it can.
pub(super) fn unavailable(state: &AppState, headers: &HeaderMap) -> Option<&'static str> {
    if state.cfg.google.is_none() {
        return Some("config");
    }
    if google::redirect_uri(&state.cfg, host(headers), SIGNIN_CALLBACK_PATH).is_some() {
        return None;
    }
    Some(if state.cfg.mode == crate::config::DeployMode::Local {
        "https"
    } else {
        "config"
    })
}

/// [`start_flow`], unless the client's IP is locked by the sign-in rate
/// limiter: then the "too many attempts" page (`429`).
pub(super) async fn start_unless_locked(
    state: &AppState,
    peer: Option<std::net::SocketAddr>,
    headers: &HeaderMap,
    purpose: FlowPurpose,
    select_account: bool,
) -> Result<Response, AppError> {
    let keys = [ip_key(client_ip(peer, headers))];
    if state.limiter.check(&keys, Instant::now()).is_err() {
        return locked_page(state, headers).await;
    }
    start_flow(state, headers, purpose, select_account).await
}

/// The page of a locked IP (`429`).
async fn locked_page(state: &AppState, headers: &HeaderMap) -> Result<Response, AppError> {
    failure_page(
        state,
        headers,
        StatusCode::TOO_MANY_REQUESTS,
        "google.locked",
    )
    .await
}

/// Send the browser to Google for `purpose`, with the flow in its signed
/// cookie for 10 minutes. Without a usable client: the generic error page.
pub(super) async fn start_flow(
    state: &AppState,
    headers: &HeaderMap,
    purpose: FlowPurpose,
    select_account: bool,
) -> Result<Response, AppError> {
    let client = state.cfg.google.as_ref();
    let redirect = google::redirect_uri(&state.cfg, host(headers), SIGNIN_CALLBACK_PATH);
    let (Some(client), Some(redirect)) = (client, redirect) else {
        return failure_page(state, headers, StatusCode::BAD_REQUEST, "google.error_hint").await;
    };
    let pkce = google::pkce().map_err(AppError::from)?;
    let flow = GoogleFlow {
        purpose,
        state: google::random_token(),
        nonce: google::random_token(),
        verifier: pkce.verifier,
        select_account,
    };
    let url = google::signin_authorize_url(
        &state.google_endpoints,
        &client.client_id,
        &redirect,
        &flow.state,
        &flow.nonce,
        &pkce.challenge,
        select_account,
    );
    let value =
        oauth_state::sign_google_flow(&state.preview_key, &flow, unix_now() + OAUTH_TTL_SECS);
    let mut res = Redirect::to(&url).into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        cookies::google_flow_cookie(state.cfg.mode, &value, OAUTH_TTL_SECS),
    );
    Ok(res)
}

/// The page of a Google sign-in that did not work: "Đăng nhập Google không
/// thành công, hãy thử lại" and `body_key`, no detail.
async fn failure_page(
    state: &AppState,
    headers: &HeaderMap,
    status: StatusCode,
    body_key: &str,
) -> Result<Response, AppError> {
    let page = Page {
        template: "error.html",
        active: "",
        user: None,
        csrf: None,
        extra: context! {
            status => status.as_u16(),
            signed_in => false,
            title_key => "google.error",
            body_key => body_key,
            back_href => "/admin/login",
            back_key => "login.submit",
        },
    };
    let html = render_page(state, headers, page).await?;
    Ok((status, html).into_response())
}

#[derive(Deserialize)]
struct SignInForm {
    #[serde(default)]
    next: String,
}

/// `POST /admin/auth/google`: the sign-in page's Google button.
async fn start_sign_in(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<SignInForm>,
) -> Result<Response, AppError> {
    let next = super::auth::safe_next(Some(&form.next)).to_string();
    start_unless_locked(&state, peer, &headers, FlowPurpose::SignIn { next }, false).await
}

#[derive(Deserialize)]
struct RetryForm {
    #[serde(default)]
    retry: String,
}

/// `POST /admin/auth/google/invite`: the invite page after Google ("choose
/// another Google account", or after a cancel) starts a new flow for the
/// invite named by the signed `retry` value, with Google's account chooser.
async fn restart_invite(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<RetryForm>,
) -> Result<Response, AppError> {
    match oauth_state::verify_invite_retry(&state.preview_key, &form.retry, unix_now()) {
        Some(link_id) => {
            let purpose = FlowPurpose::Invite { link_id };
            start_unless_locked(&state, peer, &headers, purpose, true).await
        }
        None => {
            failure_page(
                &state,
                &headers,
                StatusCode::BAD_REQUEST,
                "google.error_hint",
            )
            .await
        }
    }
}

/// The value behind "choose another Google account" for the invite `link_id`.
pub(super) fn retry_value(state: &AppState, link_id: i64) -> String {
    oauth_state::sign_invite_retry(&state.preview_key, link_id, unix_now() + OAUTH_TTL_SECS)
}

#[derive(Deserialize)]
struct CallbackQuery {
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
    csrf: &'a CsrfToken,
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
async fn callback(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    Query(query): Query<CallbackQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let cb = Callback {
        state: &state,
        headers: &headers,
        csrf: &csrf,
        keys: [ip_key(client_ip(peer, &headers))],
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

/// The person pressed Cancel on Google's page: back where they started,
/// without an error.
async fn cancelled(cb: &Callback<'_>, purpose: &FlowPurpose) -> Result<Response, AppError> {
    let to = match purpose {
        FlowPurpose::SignIn { next } if next == "/admin" => "/admin/login".to_string(),
        FlowPurpose::SignIn { next } => {
            let next: String = url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
            format!("/admin/login?next={next}")
        }
        FlowPurpose::Link { .. } => "/admin/settings/account".to_string(),
        // The callback knows the invite's row, not its token: the invite
        // page is shown here, its button restarting the flow.
        FlowPurpose::Invite { link_id } => {
            return super::invite_setup::after_google(
                cb.state, cb.headers, cb.csrf, *link_id, None,
            )
            .await;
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

/// Sign in the account linked to the Google account; else the sign-in page
/// says why (unlinked, with the Google address; or locked).
async fn sign_in(cb: &Callback<'_>, claims: &IdClaims, next: &str) -> Result<Response, AppError> {
    let state = cb.state;
    let old = cookies::read(cb.headers, cookies::names(state.cfg.mode).session);
    let result =
        user_identities::sign_in(&state.db, claims, old.as_deref(), Timestamp::now()).await;
    let (error, email) = match result {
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
            ("login.google_unlinked", Some(claims.email.as_str()))
        }
        Err(ServiceError::Conflict("disabled")) => ("login.google_disabled", None),
        Err(err) => return Err(err.into()),
    };
    cb.fail();
    let html = super::auth::login_page(state, cb.headers, cb.csrf, next, error, email).await?;
    Ok(cb
        .csrf
        .attach((StatusCode::FORBIDDEN, html).into_response()))
}

/// Step 1 of accepting an invite: the Google address is the invite's and
/// the Google account is free. Then the setup cookie and the setup form
/// (wiping no failures, as the invite pages do); else the invite page with
/// the reason.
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
        Err(ServiceError::NotFound) => {
            cb.fail();
            super::invite_setup::after_google(state, cb.headers, cb.csrf, link_id, None).await
        }
        Err(ServiceError::Conflict(code)) => {
            let key = match code {
                "google_wrong_account" => "invite.wrong_account",
                "google_taken" => "invite.google_taken",
                "invite_old" => "invite.old",
                _ => return cb.refuse().await,
            };
            cb.fail();
            let refusal = super::invite::Refusal {
                key,
                google_email: &claims.email,
            };
            super::invite_setup::after_google(state, cb.headers, cb.csrf, link_id, Some(refusal))
                .await
        }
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
