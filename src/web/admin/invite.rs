//! The public link pages: `/admin/invite/{token}` (join with an invite) and
//! `/admin/reset/{token}` (set a new password). No session needed.
//!
//! Every dead link (unknown, used, revoked, expired) gets the same page.
//! The pages send no `Referer` (the token is in the address) and are never
//! stored. They share the sign-in rate limiter, per client IP: any request
//! is refused while the IP is locked, and a POST that fails counts as a
//! failure. A POST that works counts nothing and wipes nothing: the failed
//! sign-ins of the IP stay. (Counting only after the result lets parallel
//! POSTs through the check together; that does not matter here, a link
//! token is 256 random bits.)

use std::time::Instant;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use jiff::Timestamp;
use minijinja::{Value, context};
use serde::Deserialize;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::permissions::Role;
use crate::security::rate_limit::ip_key;
use crate::services::accounts::{self, LinkKind, OpenLink};
use crate::services::{self, ServiceError};
use crate::web::client_ip::client_ip;
use crate::web::cookies;
use crate::web::extract::{CsrfForm, CsrfToken, PeerAddr};

use super::users::{local_datetime, role_key};
use super::{Page, form_error_key, locale_for, render_page};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/invite/{token}", get(show_invite).post(accept))
        .route("/admin/reset/{token}", get(show_reset).post(reset))
        // Not `no-referrer`: with that policy Chrome sends `Origin: null` on
        // the same-origin form POST and `require_same_origin` rightly refuses
        // it. `same-origin` still never sends the token to another site.
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
}

#[derive(Deserialize)]
struct AcceptForm {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    password_confirm: String,
}

#[derive(Deserialize)]
struct ResetForm {
    #[serde(default)]
    password: String,
    #[serde(default)]
    password_confirm: String,
}

/// The catalog key of what a role may do, as the invite page says it.
fn intro_key(role: Role) -> &'static str {
    match role {
        Role::Admin => "invite.intro_admin",
        Role::Editor => "invite.intro_editor",
        Role::Author => "invite.intro_author",
    }
}

/// What the page shows besides the form fields.
enum View<'a> {
    /// Any dead link: the same page whatever the reason.
    Dead,
    /// The IP is locked by the limiter for this many minutes.
    Locked(u64),
    /// The form of a live link, with what was typed and the problem.
    Form {
        link: &'a OpenLink,
        typed: Option<&'a AcceptForm>,
        error: Option<&'static str>,
    },
    /// The reset worked.
    Done,
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    csrf: &str,
    kind: LinkKind,
    token: &str,
    view: View<'_>,
) -> Result<Html<String>, AppError> {
    let locale = locale_for(headers, None);
    let site = services::settings::site(&state.db).await?;
    let extra = match view {
        View::Dead => context! { dead => true },
        View::Locked(minutes) => context! { locked_minutes => minutes },
        View::Done => context! { done => true },
        View::Form { link, typed, error } => context! {
            // A hex token, checked live by the service: safe in the address.
            action => Value::from_safe_string(format!("/admin/{}/{}", kind.code(), token)),
            site_title => &site.title,
            name => &link.display_name,
            role_key => role_key(link.role),
            intro_key => intro_key(link.role),
            invited_by => link.invited_by.clone().unwrap_or_else(|| site.title.clone()),
            expires => local_datetime(locale, &site.timezone, &link.expires_at),
            display_name => typed.map_or(link.display_name.as_str(), |f| f.display_name.as_str()),
            username => typed.map(|f| f.username.as_str()),
            error => error,
        },
    };
    let template = match kind {
        LinkKind::Invite => "invite.html",
        LinkKind::Reset => "reset.html",
    };
    let page = Page {
        template,
        active: "",
        user: None,
        csrf: Some(csrf),
        extra,
    };
    render_page(state, headers, page).await
}

/// The limiter key of the client.
fn limiter_key(peer: Option<std::net::SocketAddr>, headers: &HeaderMap) -> [String; 1] {
    [ip_key(client_ip(peer, headers))]
}

/// The page of a link for a GET: the form, the dead page or the lock.
async fn show(
    state: &AppState,
    peer: Option<std::net::SocketAddr>,
    headers: &HeaderMap,
    csrf: &CsrfToken,
    kind: LinkKind,
    token: &str,
) -> Result<Response, AppError> {
    let (status, html) = if let Err(remaining) = state
        .limiter
        .check(&limiter_key(peer, headers), Instant::now())
    {
        let view = View::Locked(minutes(remaining));
        let html = render(state, headers, &csrf.value, kind, token, view).await?;
        (StatusCode::TOO_MANY_REQUESTS, html)
    } else {
        match accounts::open_link(&state.db, kind, token, Timestamp::now()).await {
            Ok(link) => {
                let view = View::Form {
                    link: &link,
                    typed: None,
                    error: None,
                };
                let html = render(state, headers, &csrf.value, kind, token, view).await?;
                (StatusCode::OK, html)
            }
            Err(ServiceError::NotFound) => {
                let html = render(state, headers, &csrf.value, kind, token, View::Dead).await?;
                (StatusCode::NOT_FOUND, html)
            }
            Err(err) => return Err(err.into()),
        }
    };
    Ok(csrf.attach((status, html).into_response()))
}

fn minutes(remaining: std::time::Duration) -> u64 {
    remaining.as_secs().div_ceil(60).max(1)
}

async fn show_invite(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    Path(token): Path<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    show(&state, peer, &headers, &csrf, LinkKind::Invite, &token).await
}

async fn show_reset(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    Path(token): Path<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    show(&state, peer, &headers, &csrf, LinkKind::Reset, &token).await
}

/// What a POST to a link page did, for [`answer`].
enum Outcome {
    Locked(u64),
    Dead,
    Invalid(&'static str),
}

/// The page for a POST that did not succeed.
async fn answer(
    state: &AppState,
    headers: &HeaderMap,
    csrf: &CsrfToken,
    kind: LinkKind,
    token: &str,
    typed: Option<&AcceptForm>,
    outcome: Outcome,
) -> Result<Response, AppError> {
    // A form problem shows the form again, if the link still works.
    let link = match outcome {
        Outcome::Invalid(key) => {
            match accounts::open_link(&state.db, kind, token, Timestamp::now()).await {
                Ok(link) => Some((link, key)),
                Err(ServiceError::NotFound) => None,
                Err(err) => return Err(err.into()),
            }
        }
        Outcome::Locked(_) | Outcome::Dead => None,
    };
    let (status, view) = match (&outcome, &link) {
        (Outcome::Locked(m), _) => (StatusCode::TOO_MANY_REQUESTS, View::Locked(*m)),
        (_, Some((link, key))) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            View::Form {
                link,
                typed,
                error: Some(key),
            },
        ),
        _ => (StatusCode::NOT_FOUND, View::Dead),
    };
    let html = render(state, headers, &csrf.value, kind, token, view).await?;
    Ok(csrf.attach((status, html).into_response()))
}

/// Accept an invite: the account is made and the browser signed in as it.
async fn accept(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    Path(token): Path<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<AcceptForm>,
) -> Result<Response, AppError> {
    let keys = limiter_key(peer, &headers);
    let kind = LinkKind::Invite;
    if let Err(remaining) = state.limiter.check(&keys, Instant::now()) {
        let outcome = Outcome::Locked(minutes(remaining));
        return answer(&state, &headers, &csrf, kind, &token, None, outcome).await;
    }
    let old = cookies::read(&headers, cookies::names(state.cfg.mode).session);
    let result = accounts::accept_invite(
        &state.db,
        &token,
        &form.display_name,
        &form.username,
        &form.password,
        &form.password_confirm,
        old.as_deref(),
        Timestamp::now(),
    )
    .await;
    let outcome = match result {
        Ok(session) => {
            tracing::info!(user_id = session.user_id, "invite accepted");
            return Ok((
                [(
                    header::SET_COOKIE,
                    cookies::session_cookie(state.cfg.mode, &session.token),
                )],
                Redirect::to("/admin"),
            )
                .into_response());
        }
        Err(ServiceError::NotFound) => Outcome::Dead,
        Err(err) => match form_error_key(&err) {
            Some(key) => Outcome::Invalid(key),
            None => return Err(err.into()),
        },
    };
    state.limiter.fail(&keys, Instant::now());
    answer(&state, &headers, &csrf, kind, &token, Some(&form), outcome).await
}

/// Set a new password through a reset link; every session of the account
/// ends, so the page then points to sign-in.
async fn reset(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    Path(token): Path<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<ResetForm>,
) -> Result<Response, AppError> {
    let keys = limiter_key(peer, &headers);
    let kind = LinkKind::Reset;
    if let Err(remaining) = state.limiter.check(&keys, Instant::now()) {
        let outcome = Outcome::Locked(minutes(remaining));
        return answer(&state, &headers, &csrf, kind, &token, None, outcome).await;
    }
    let result = accounts::reset_password(
        &state.db,
        &token,
        &form.password,
        &form.password_confirm,
        Timestamp::now(),
    )
    .await;
    let outcome = match result {
        Ok(()) => {
            let html = render(&state, &headers, &csrf.value, kind, &token, View::Done).await?;
            return Ok(csrf.attach(html.into_response()));
        }
        Err(ServiceError::NotFound) => Outcome::Dead,
        Err(err) => match form_error_key(&err) {
            Some(key) => Outcome::Invalid(key),
            None => return Err(err.into()),
        },
    };
    state.limiter.fail(&keys, Instant::now());
    answer(&state, &headers, &csrf, kind, &token, None, outcome).await
}
