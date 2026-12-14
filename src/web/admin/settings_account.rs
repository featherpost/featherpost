//! Settings › Account and Appearance: what each signed-in person changes
//! about their own account (name, password, other sessions, the Google
//! link) and the admin language and colour mode.

use std::time::Instant;

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::settings::{Empty, Messages, Section, render};
use crate::app::AppState;
use crate::error::AppError;
use crate::security::oauth_state::FlowPurpose;
use crate::services::{self, ServiceError, user_identities};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PeerAddr};

#[derive(Deserialize)]
pub(super) struct PasswordForm {
    current_password: String,
    new_password: String,
    password_confirm: String,
}

#[derive(Deserialize)]
pub(super) struct UsernameForm {
    username: String,
    current_password: String,
}

#[derive(Deserialize)]
pub(super) struct PreferencesForm {
    locale: String,
    color_mode: String,
}

pub(super) async fn change_username(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<UsernameForm>,
) -> Result<Response, AppError> {
    // Same limit as the password form: both check the current password.
    let keys = [format!("user:{}", current.user.id)];
    if let Err(remaining) = state.limiter.attempt(&keys, Instant::now()) {
        let messages = Messages {
            username_error: Some("login.locked"),
            username_value: Some(form.username),
            locked_minutes: Some(remaining.as_secs().div_ceil(60).max(1)),
            ..Messages::default()
        };
        return render(
            &state,
            &headers,
            &current,
            &csrf,
            StatusCode::TOO_MANY_REQUESTS,
            Section::Account,
            false,
            messages,
        )
        .await;
    }
    let result = services::users::change_username(
        &state.db,
        current.user.id,
        &form.current_password,
        &form.username,
    )
    .await;
    if !matches!(result, Err(ServiceError::InvalidCredentials)) {
        state.limiter.succeed(&keys);
    }
    let key = match result {
        Ok(()) => return Ok(Redirect::to("/admin/settings/account?saved=username").into_response()),
        Err(ServiceError::InvalidCredentials) => "error.current_password",
        Err(err) => super::form_error_key(&err).ok_or(err)?,
    };
    let messages = Messages {
        username_error: Some(key),
        username_value: Some(form.username),
        ..Messages::default()
    };
    render(
        &state,
        &headers,
        &current,
        &csrf,
        StatusCode::UNPROCESSABLE_ENTITY,
        Section::Account,
        false,
        messages,
    )
    .await
}

pub(super) async fn change_password(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<PasswordForm>,
) -> Result<Response, AppError> {
    // Guessing the current password with a stolen session is limited like sign-in.
    let keys = [format!("user:{}", current.user.id)];
    if let Err(remaining) = state.limiter.attempt(&keys, Instant::now()) {
        let messages = Messages {
            password_error: Some("login.locked"),
            locked_minutes: Some(remaining.as_secs().div_ceil(60).max(1)),
            ..Messages::default()
        };
        return render(
            &state,
            &headers,
            &current,
            &csrf,
            StatusCode::TOO_MANY_REQUESTS,
            Section::Account,
            false,
            messages,
        )
        .await;
    }
    let result = services::users::change_password(
        &state.db,
        current.user.id,
        &form.current_password,
        &form.new_password,
        &form.password_confirm,
        &current.token,
    )
    .await;
    if !matches!(result, Err(ServiceError::InvalidCredentials)) {
        state.limiter.succeed(&keys);
    }
    let key = match result {
        Ok(()) => return Ok(Redirect::to("/admin/settings/account?saved=password").into_response()),
        Err(ServiceError::InvalidCredentials) => "error.current_password",
        Err(err) => super::form_error_key(&err).ok_or(err)?,
    };
    let messages = Messages {
        password_error: Some(key),
        ..Messages::default()
    };
    render(
        &state,
        &headers,
        &current,
        &csrf,
        StatusCode::UNPROCESSABLE_ENTITY,
        Section::Account,
        false,
        messages,
    )
    .await
}

pub(super) async fn revoke_sessions(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    services::auth::revoke_other_sessions(&state.db, current.user.id, &current.token).await?;
    Ok(Redirect::to("/admin/settings/account?saved=sessions").into_response())
}

#[derive(Deserialize)]
pub(super) struct GooglePasswordForm {
    current_password: String,
}

/// Check the current password before the Google link changes, limited like
/// the password form. A Google link signs in without the password and
/// outlives a password change, so a borrowed session must not be enough to
/// add one. `Err` is the Account page with the error.
async fn confirm_for_google(
    state: &AppState,
    current: &CurrentUser,
    csrf: &CsrfToken,
    headers: &HeaderMap,
    password: &str,
    failed_action: &str,
) -> Result<(), Result<Response, AppError>> {
    let keys = [format!("user:{}", current.user.id)];
    if let Err(remaining) = state.limiter.attempt(&keys, Instant::now()) {
        let messages = Messages {
            google_error: Some("login.locked"),
            locked_minutes: Some(remaining.as_secs().div_ceil(60).max(1)),
            ..Messages::default()
        };
        let page = render(
            state,
            headers,
            current,
            csrf,
            StatusCode::TOO_MANY_REQUESTS,
            Section::Account,
            false,
            messages,
        );
        return Err(page.await);
    }
    let checked =
        services::users::verify_password(&state.db, current.user.id, password, failed_action).await;
    if !matches!(checked, Err(ServiceError::InvalidCredentials)) {
        state.limiter.succeed(&keys);
    }
    let key = match checked {
        Ok(()) => return Ok(()),
        Err(ServiceError::InvalidCredentials) => "error.current_password",
        Err(err) => return Err(Err(err.into())),
    };
    let messages = Messages {
        google_error: Some(key),
        ..Messages::default()
    };
    let page = render(
        state,
        headers,
        current,
        csrf,
        StatusCode::UNPROCESSABLE_ENTITY,
        Section::Account,
        false,
        messages,
    );
    Err(page.await)
}

/// `POST …/account/google/link`: after the current password, Google's
/// sign-in page, to link the Google account chosen there to this account.
pub(super) async fn link_google(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PeerAddr(peer): PeerAddr,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<GooglePasswordForm>,
) -> Result<Response, AppError> {
    if let Err(page) = confirm_for_google(
        &state,
        &current,
        &csrf,
        &headers,
        &form.current_password,
        "user.google_link_password_failed",
    )
    .await
    {
        return page;
    }
    let purpose = FlowPurpose::Link {
        user_id: current.user.id,
    };
    super::google::start_unless_locked(&state, peer, &headers, purpose, false).await
}

/// `POST …/account/google/unlink`: after the current password, remove this
/// account's Google link; its sessions stay.
pub(super) async fn unlink_google(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<GooglePasswordForm>,
) -> Result<Response, AppError> {
    if let Err(page) = confirm_for_google(
        &state,
        &current,
        &csrf,
        &headers,
        &form.current_password,
        "user.google_unlink_password_failed",
    )
    .await
    {
        return page;
    }
    let to = match user_identities::unlink(&state.db, &current.user, jiff::Timestamp::now()).await {
        Ok(()) => "/admin/settings/account?saved=google_unlinked",
        // Nothing linked (a second click): nothing was removed, nothing to say.
        Err(ServiceError::NotFound) => "/admin/settings/account",
        Err(err) => return Err(err.into()),
    };
    Ok(Redirect::to(to).into_response())
}

pub(super) async fn save_preferences(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<PreferencesForm>,
) -> Result<Response, AppError> {
    let locale = (form.locale != "auto").then_some(form.locale.as_str());
    match services::users::set_preferences(&state.db, current.user.id, locale, &form.color_mode)
        .await
    {
        Ok(()) => Ok(Redirect::to("/admin/settings/appearance?saved=preferences").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                preferences_error: Some(key),
                ..Messages::default()
            };
            render(
                &state,
                &headers,
                &current,
                &csrf,
                StatusCode::UNPROCESSABLE_ENTITY,
                Section::Appearance,
                false,
                messages,
            )
            .await
        }
    }
}
