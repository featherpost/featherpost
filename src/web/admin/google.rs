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
//!
//! This file holds the routes and the start of a flow; the callback is in
//! `google_callback.rs`.

use std::time::Instant;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use jiff::Timestamp;
use minijinja::context;
use serde::Deserialize;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::oauth_state::{self, FlowPurpose, GoogleFlow, GoogleNotice, OAUTH_TTL_SECS};
use crate::security::rate_limit::ip_key;
use crate::services::google;
use crate::web::client_ip::client_ip;
use crate::web::cookies;
use crate::web::extract::{CsrfForm, PeerAddr};

use super::google_callback::callback;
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

pub(super) fn host(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::HOST).and_then(|v| v.to_str().ok())
}

pub(super) fn unix_now() -> i64 {
    Timestamp::now().as_second()
}

/// The Google notice the callback redirected with, when its cookie
/// verifies.
pub(super) fn read_notice(state: &AppState, headers: &HeaderMap) -> Option<GoogleNotice> {
    let value = cookies::read(headers, cookies::GOOGLE_NOTICE)?;
    oauth_state::verify_google_notice(&state.preview_key, &value, unix_now())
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
    let keys = [ip_key(client_ip(
        state.cfg.mode,
        &state.cfg.trusted_proxies,
        peer,
        headers,
    ))];
    if state.limiter.check(&keys, Instant::now()).is_err() {
        return locked_page(state, headers).await;
    }
    start_flow(state, headers, purpose, select_account).await
}

/// The page of a locked IP (`429`).
pub(super) async fn locked_page(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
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
pub(super) async fn failure_page(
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
