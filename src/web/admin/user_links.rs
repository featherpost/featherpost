//! Links made on the members screen: invites (made, renewed, revoked) and
//! password reset links, shown once in a dialog and optionally emailed.
//! Accepting an invite is `invite.rs`.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use jiff::Timestamp;
use minijinja::{Value, context};
use serde::Deserialize;

use super::users::{Empty, chosen_role, local_datetime, members_page, refused, role_key};
use super::{form_error_key, locale_for};
use crate::app::AppState;
use crate::error::AppError;
use crate::security::permissions::Role;
use crate::services::accounts::{self, LinkKind};
use crate::services::{self, ServiceError};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

#[derive(Deserialize)]
pub(super) struct InviteForm {
    /// The invitee's Google address.
    #[serde(default)]
    email: String,
    #[serde(default)]
    role: String,
}

#[derive(Deserialize)]
pub(super) struct EmailForm {
    #[serde(default)]
    token: String,
    #[serde(default)]
    to: String,
}

/// The invite dialog over the list, with what was typed and the problem.
async fn invite_dialog(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &str,
    form: Option<&InviteForm>,
    error: Option<&str>,
) -> Result<Html<String>, AppError> {
    let role = form
        .and_then(|f| chosen_role(&f.role))
        .unwrap_or(Role::Author);
    let extra = context! {
        invite_form => context! {
            email => form.map_or("", |f| f.email.as_str()),
            role => role.code(),
            error => error,
        },
    };
    members_page(state, headers, current, csrf, "users.html", extra).await
}

pub(super) async fn invite_form(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if !super::google::available(&state, &headers) {
        return no_google(&state, &headers, &current, &csrf, StatusCode::OK).await;
    }
    let html = invite_dialog(&state, &headers, &current, &csrf.value, None, None).await?;
    Ok(csrf.attach(html.into_response()))
}

/// The list with "Google must be set up to invite": an invite can only be
/// accepted with Google, so none is made without it.
async fn no_google(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
) -> Result<Response, AppError> {
    let extra = context! { error => "members.invite_needs_google" };
    let html = members_page(state, headers, current, &csrf.value, "users.html", extra).await?;
    Ok(csrf.attach((status, html).into_response()))
}

pub(super) async fn invite(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<InviteForm>,
) -> Result<Response, AppError> {
    if !super::google::available(&state, &headers) {
        return no_google(&state, &headers, &current, &csrf, StatusCode::CONFLICT).await;
    }
    let Some(role) = chosen_role(&form.role) else {
        let html = invite_dialog(
            &state,
            &headers,
            &current,
            &csrf.value,
            Some(&form),
            Some("members.error_role"),
        )
        .await?;
        return Ok((StatusCode::UNPROCESSABLE_ENTITY, html).into_response());
    };
    match accounts::invite(
        &state.db,
        &current.user,
        &form.email,
        role,
        Timestamp::now(),
    )
    .await
    {
        Ok(link) => {
            let shown = Shown {
                kind: LinkKind::Invite,
                token: &link.token,
                email_action: format!("/admin/users/invites/{}/email", link.id),
            };
            let html =
                link_dialog(&state, &headers, &current, &csrf.value, &shown, Mail::None).await?;
            Ok(unstored(StatusCode::OK, html))
        }
        Err(err) => match form_error_key(&err) {
            Some(key) => {
                let html = invite_dialog(
                    &state,
                    &headers,
                    &current,
                    &csrf.value,
                    Some(&form),
                    Some(key),
                )
                .await?;
                Ok((StatusCode::UNPROCESSABLE_ENTITY, html).into_response())
            }
            None => Err(err.into()),
        },
    }
}

/// A link just made (or being emailed), shown in the "link created" dialog.
struct Shown<'a> {
    kind: LinkKind,
    token: &'a str,
    /// Where "Gửi qua email" posts.
    email_action: String,
}

/// What the email part of the link dialog says.
enum Mail<'a> {
    None,
    Sent,
    Failed { key: &'static str, to: &'a str },
}

/// A page that shows a link: never stored, so Back after "Xong" cannot show
/// it again (set here as well as by the admin-wide layer, which only fills
/// in a missing value).
fn unstored(status: StatusCode, html: Html<String>) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        html,
    )
        .into_response()
}

/// The members screen under the dialog that shows a link once: the full
/// address, Copy, Share, "Gửi qua email" (only with SMTP) and the notes.
async fn link_dialog(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &str,
    shown: &Shown<'_>,
    mail: Mail<'_>,
) -> Result<Html<String>, AppError> {
    let now = Timestamp::now();
    let locale = locale_for(headers, Some(current));
    let site = services::settings::site(&state.db).await?;
    let open = accounts::open_link(&state.db, shown.kind, shown.token, now).await?;
    let base = super::csp::admin_origin(state, headers).unwrap_or_default();
    // Built from the admin origin (a checked host) and a hex token; it
    // goes into markup unescaped, so the token's shape is checked.
    if !crate::security::tokens::is_token(shown.token) {
        return Err(AppError::Internal(anyhow::anyhow!(
            "a link token of the wrong shape"
        )));
    }
    let url = format!("{base}/admin/{}/{}", shown.kind.code(), shown.token);
    let (email_sent, email_error, email_to) = match mail {
        Mail::None => (false, None, ""),
        Mail::Sent => (true, None, ""),
        Mail::Failed { key, to } => (false, Some(key), to),
    };
    let extra = context! {
        new_link => context! {
            kind => shown.kind.code(),
            url => Value::from_safe_string(url),
            token => shown.token,
            // An invite names its address (or, made before invites carried
            // one, its name); a reset link the account.
            display_name => open.email.unwrap_or(open.display_name),
            role_key => role_key(open.role),
            expires => local_datetime(locale, &site.timezone, &open.expires_at),
            email_on => state.senders.email_configured(),
            email_action => Value::from_safe_string(shown.email_action.clone()),
            email_sent => email_sent,
            email_error => email_error,
            email_to => email_to,
        },
    };
    members_page(state, headers, current, csrf, "users.html", extra).await
}

pub(super) async fn renew(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let link = match accounts::renew_invite(&state.db, &current.user, id, Timestamp::now()).await {
        Ok(link) => link,
        Err(err) => return refused(err),
    };
    let shown = Shown {
        kind: LinkKind::Invite,
        token: &link.token,
        email_action: format!("/admin/users/invites/{}/email", link.id),
    };
    let html = link_dialog(&state, &headers, &current, &csrf.value, &shown, Mail::None).await?;
    Ok(unstored(StatusCode::OK, html))
}

pub(super) async fn revoke(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    accounts::revoke_invite(&state.db, &current.user, id, Timestamp::now()).await?;
    Ok(Redirect::to("/admin/users?done=revoked").into_response())
}

pub(super) async fn reset_link(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let link =
        match accounts::create_reset_link(&state.db, &current.user, id, Timestamp::now()).await {
            Ok(link) => link,
            Err(err) => return refused(err),
        };
    let shown = Shown {
        kind: LinkKind::Reset,
        token: &link.token,
        email_action: format!("/admin/users/{id}/reset-link/email"),
    };
    let html = link_dialog(&state, &headers, &current, &csrf.value, &shown, Mail::None).await?;
    Ok(unstored(StatusCode::OK, html))
}

pub(super) async fn email_invite(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<EmailForm>,
) -> Result<Response, AppError> {
    let shown = Shown {
        kind: LinkKind::Invite,
        token: &form.token,
        email_action: format!("/admin/users/invites/{id}/email"),
    };
    email_link(&state, &headers, &current, &csrf, &shown, &form.to).await
}

pub(super) async fn email_reset(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<EmailForm>,
) -> Result<Response, AppError> {
    let shown = Shown {
        kind: LinkKind::Reset,
        token: &form.token,
        email_action: format!("/admin/users/{id}/reset-link/email"),
    };
    email_link(&state, &headers, &current, &csrf, &shown, &form.to).await
}

/// "Gửi qua email": send the link just shown, then show the same dialog
/// again with the outcome. A dead link, or one of the other kind, is 404.
async fn email_link(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    shown: &Shown<'_>,
    to: &str,
) -> Result<Response, AppError> {
    let now = Timestamp::now();
    // The link must be live and of the kind the address names.
    accounts::open_link(&state.db, shown.kind, shown.token, now).await?;
    let base = super::csp::admin_origin(state, headers).unwrap_or_default();
    let sent = accounts::send_link_email(
        &state.db,
        state.senders.as_ref(),
        &current.user,
        shown.token,
        &base,
        to,
        now,
    )
    .await;
    let (mail, status) = match sent {
        Ok(()) => (Mail::Sent, StatusCode::OK),
        Err(ServiceError::Refused { key, .. }) => {
            (Mail::Failed { key, to }, StatusCode::UNPROCESSABLE_ENTITY)
        }
        Err(ServiceError::Conflict("email_off")) => return Err(AppError::NotFound),
        Err(err @ ServiceError::Conflict("invite_old")) => return refused(err),
        Err(err) => match form_error_key(&err) {
            Some(key) => (Mail::Failed { key, to }, StatusCode::UNPROCESSABLE_ENTITY),
            None => return Err(err.into()),
        },
    };
    let html = link_dialog(state, headers, current, &csrf.value, shown, mail).await?;
    Ok(unstored(status, html))
}
