//! The public link pages: `/admin/invite/{token}` (an invite, accepted
//! only with the Google account of its address: its button starts the
//! Google flow, and after Google `/admin/invite/resume` holds the
//! first-time setup) and `/admin/reset/{token}` (set a new password). No
//! session needed.
//!
//! Every dead link (unknown, used, revoked, expired) gets the same page.
//! The pages send no `Referer` (the token is in the address) and are never
//! stored. They share the sign-in rate limiter, per client IP: any request
//! is refused while the IP is locked, and a POST that fails counts as a
//! failure. A POST that works counts nothing and wipes nothing: the failed
//! sign-ins of the IP stay. (Counting only after the result lets parallel
//! POSTs through the check together; that does not matter here, a link
//! token is 256 random bits.)
//!
//! This file holds the routes and the link pages; what follows Google (the
//! invite page again, the first-time setup) is in `invite_setup.rs`.

use std::time::Instant;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use jiff::Timestamp;
use minijinja::{Value, context};
use serde::Deserialize;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::oauth_state::{FlowPurpose, InviteSetup};
use crate::security::permissions::Role;
use crate::security::rate_limit::ip_key;
use crate::services::accounts::{self, LinkKind, OpenLink};
use crate::services::{self, ServiceError};
use crate::web::client_ip::client_ip;
use crate::web::extract::{CsrfForm, CsrfToken, PeerAddr};

use super::invite_setup::{finish_setup, show_setup};
use super::users::{local_datetime, role_key};
use super::{Page, form_error_key, render_page};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/invite/{token}", get(show_invite))
        .route("/admin/invite/{token}/google", post(start_google))
        .route("/admin/invite/resume", get(show_setup).post(finish_setup))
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
struct Empty {}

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
pub(super) enum View<'a> {
    /// Any dead link: the same page whatever the reason.
    Dead,
    /// The IP is locked by the limiter for this many minutes.
    Locked(u64),
    /// The page of a live link (by its token), with the form's problem.
    Form {
        link: &'a OpenLink,
        token: &'a str,
        error: Option<&'static str>,
    },
    /// The invite page after Google, known by its row only: its button
    /// restarts the flow with a signed value instead of the token.
    AfterGoogle {
        link: &'a OpenLink,
        refusal: Option<Refusal<'a>>,
        retry: String,
    },
    /// The first-time setup, after Google confirmed the invited address.
    Setup {
        link: &'a OpenLink,
        setup: &'a InviteSetup,
        display_name: &'a str,
        username: &'a str,
        error: Option<&'static str>,
    },
    /// The reset worked.
    Done,
}

/// Why Google did not open an invite: a catalog key, and the Google
/// address that was used.
pub(super) struct Refusal<'a> {
    pub key: &'static str,
    pub google_email: &'a str,
}

pub(super) async fn render(
    state: &AppState,
    headers: &HeaderMap,
    csrf: &str,
    kind: LinkKind,
    view: View<'_>,
) -> Result<Html<String>, AppError> {
    let locale = super::locale_for_visitor(state, headers).await;
    let site = services::settings::site(&state.db).await?;
    let link_context = |link: &OpenLink| {
        context! {
            site_title => &site.title,
            name => &link.display_name,
            role_key => role_key(link.role),
            intro_key => intro_key(link.role),
            invited_by => link.invited_by.clone().unwrap_or_else(|| site.title.clone()),
            expires => local_datetime(locale, &site.timezone, &link.expires_at),
            email => &link.email,
        }
    };
    let google_why = super::google::unavailable(state, headers);
    let google = google_why.is_none();
    let extra = match view {
        View::Dead => context! { dead => true },
        // The service found the link by this token, so it has the token's
        // shape; checked again here because it goes into markup unescaped.
        View::Form { token, .. } if !crate::security::tokens::is_token(token) => {
            context! { dead => true }
        }
        View::Locked(minutes) => context! { locked_minutes => minutes },
        View::Done => context! { done => true },
        // A hex token, checked live by the service: safe in the address.
        View::Form { link, token, error } => match kind {
            LinkKind::Reset => context! {
                action => Value::from_safe_string(format!("/admin/reset/{token}")),
                error => error,
                ..link_context(link)
            },
            LinkKind::Invite => context! {
                google_action => Value::from_safe_string(format!("/admin/invite/{token}/google")),
                google => google,
                google_why => google_why,
                retry_button => false,
                error => error,
                google_email => None::<&str>,
                ..link_context(link)
            },
        },
        View::AfterGoogle {
            link,
            refusal,
            retry,
        } => context! {
            google_action => Value::from_safe_string("/admin/auth/google/invite".to_string()),
            retry => retry,
            google => google,
            google_why => google_why,
            retry_button => refusal.is_some(),
            error => refusal.as_ref().map(|r| r.key),
            google_email => refusal.as_ref().map(|r| r.google_email),
            ..link_context(link)
        },
        View::Setup {
            link,
            setup,
            display_name,
            username,
            error,
        } => context! {
            setup => true,
            hello_name => setup.name.as_deref().unwrap_or(display_name),
            setup_email => &setup.email,
            display_name => display_name,
            username => username,
            error => error,
            ..link_context(link)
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
pub(super) fn limiter_key(
    state: &AppState,
    peer: Option<std::net::SocketAddr>,
    headers: &HeaderMap,
) -> [String; 1] {
    [ip_key(client_ip(
        state.cfg.mode,
        &state.cfg.trusted_proxies,
        peer,
        headers,
    ))]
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
        .check(&limiter_key(state, peer, headers), Instant::now())
    {
        let view = View::Locked(minutes(remaining));
        let html = render(state, headers, &csrf.value, kind, view).await?;
        (StatusCode::TOO_MANY_REQUESTS, html)
    } else {
        match accounts::open_link(&state.db, kind, token, Timestamp::now()).await {
            Ok(link) => {
                let view = View::Form {
                    link: &link,
                    token,
                    error: None,
                };
                let html = render(state, headers, &csrf.value, kind, view).await?;
                (StatusCode::OK, html)
            }
            Err(ServiceError::NotFound) => {
                let html = render(state, headers, &csrf.value, kind, View::Dead).await?;
                (StatusCode::NOT_FOUND, html)
            }
            Err(err) => return Err(err.into()),
        }
    };
    Ok(csrf.attach((status, html).into_response()))
}

pub(super) fn minutes(remaining: std::time::Duration) -> u64 {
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
                token,
                error: Some(key),
            },
        ),
        _ => (StatusCode::NOT_FOUND, View::Dead),
    };
    let html = render(state, headers, &csrf.value, kind, view).await?;
    Ok(csrf.attach((status, html).into_response()))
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
    let keys = limiter_key(&state, peer, &headers);
    let kind = LinkKind::Reset;
    if let Err(remaining) = state.limiter.check(&keys, Instant::now()) {
        let outcome = Outcome::Locked(minutes(remaining));
        return answer(&state, &headers, &csrf, kind, &token, outcome).await;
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
            let html = render(&state, &headers, &csrf.value, kind, View::Done).await?;
            return Ok(csrf.attach(html.into_response()));
        }
        Err(ServiceError::NotFound) => Outcome::Dead,
        Err(err) => match form_error_key(&err) {
            Some(key) => Outcome::Invalid(key),
            None => return Err(err.into()),
        },
    };
    state.limiter.fail(&keys, Instant::now());
    answer(&state, &headers, &csrf, kind, &token, outcome).await
}

/// `POST /admin/invite/{token}/google`: "Tiếp tục với Google". A live
/// invite with an address starts the Google flow, which keeps the invite's
/// row ID (never the token).
async fn start_google(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    Path(token): Path<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let keys = limiter_key(&state, peer, &headers);
    let kind = LinkKind::Invite;
    if let Err(remaining) = state.limiter.check(&keys, Instant::now()) {
        let outcome = Outcome::Locked(minutes(remaining));
        return answer(&state, &headers, &csrf, kind, &token, outcome).await;
    }
    let outcome = match accounts::open_link(&state.db, kind, &token, Timestamp::now()).await {
        Ok(link) if link.email.is_some() => {
            let purpose = FlowPurpose::Invite { link_id: link.id };
            return super::google::start_flow(&state, &headers, purpose, false).await;
        }
        Ok(_) => Outcome::Invalid("invite.old"),
        Err(ServiceError::NotFound) => Outcome::Dead,
        Err(err) => return Err(err.into()),
    };
    state.limiter.fail(&keys, Instant::now());
    answer(&state, &headers, &csrf, kind, &token, outcome).await
}
