//! Account settings: account name, password, other sessions, admin language
//! and colour mode.

use std::time::Instant;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::context;
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::services::{self, ServiceError};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/settings", get(show_settings))
        .route("/admin/settings/site", post(save_site))
        .route("/admin/settings/username", post(change_username))
        .route("/admin/settings/password", post(change_password))
        .route("/admin/settings/sessions", post(revoke_sessions))
        .route("/admin/settings/preferences", post(save_preferences))
}

#[derive(Deserialize)]
struct SavedQuery {
    saved: Option<String>,
}

#[derive(Deserialize)]
struct PasswordForm {
    current_password: String,
    new_password: String,
    password_confirm: String,
}

#[derive(Deserialize)]
struct UsernameForm {
    username: String,
    current_password: String,
}

#[derive(Deserialize)]
struct SiteForm {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

#[derive(Deserialize)]
struct PreferencesForm {
    locale: String,
    color_mode: String,
}

#[derive(Deserialize)]
struct Empty {}

/// Errors and notices shown on the settings page.
#[derive(Default)]
struct Messages {
    saved: Option<&'static str>,
    password_error: Option<&'static str>,
    username_error: Option<&'static str>,
    /// The account name typed in the rename form, shown again on error.
    username_value: Option<String>,
    locked_minutes: Option<u64>,
    preferences_error: Option<&'static str>,
    site_error: Option<&'static str>,
    /// The values typed in the Site form; the stored ones when `None`.
    site_values: Option<SiteValues>,
}

struct SiteValues {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

async fn show_settings(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<SavedQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let saved = match query.saved.as_deref() {
        Some("site") => Some("settings.saved_site"),
        Some("username") => Some("settings.saved_username"),
        Some("password") => Some("settings.saved_password"),
        Some("sessions") => Some("settings.saved_sessions"),
        Some("preferences") => Some("settings.saved_preferences"),
        _ => None,
    };
    let messages = Messages {
        saved,
        ..Messages::default()
    };
    render(&state, &headers, &current, &csrf, StatusCode::OK, messages).await
}

async fn save_site(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<SiteForm>,
) -> Result<Response, AppError> {
    let input = services::settings::SiteInput {
        title: &form.title,
        description: &form.description,
        language: &form.language,
        timezone: &form.timezone,
    };
    match services::settings::save_site(&state.db, &current.user, &input).await {
        Ok(()) => Ok(Redirect::to("/admin/settings?saved=site").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                site_error: Some(key),
                site_values: Some(SiteValues {
                    title: form.title,
                    description: form.description,
                    language: form.language,
                    timezone: form.timezone,
                }),
                ..Messages::default()
            };
            render(
                &state,
                &headers,
                &current,
                &csrf,
                StatusCode::UNPROCESSABLE_ENTITY,
                messages,
            )
            .await
        }
    }
}

async fn change_username(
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
        Ok(()) => return Ok(Redirect::to("/admin/settings?saved=username#account").into_response()),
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
        messages,
    )
    .await
}

async fn change_password(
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
        Ok(()) => return Ok(Redirect::to("/admin/settings?saved=password#account").into_response()),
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
        messages,
    )
    .await
}

async fn revoke_sessions(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    services::auth::revoke_other_sessions(&state.db, current.user.id, &current.token).await?;
    Ok(Redirect::to("/admin/settings?saved=sessions#account").into_response())
}

async fn save_preferences(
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
        Ok(()) => Ok(Redirect::to("/admin/settings?saved=preferences#appearance").into_response()),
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
                messages,
            )
            .await
        }
    }
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    messages: Messages,
) -> Result<Response, AppError> {
    let site_values = match messages.site_values {
        Some(values) => values,
        None => {
            let site = services::settings::site(&state.db).await?;
            SiteValues {
                title: site.title,
                description: site.description,
                language: site.language.code().to_string(),
                timezone: site.timezone_name,
            }
        }
    };
    let page = super::Page {
        template: "settings.html",
        active: "settings",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            saved => messages.saved,
            password_error => messages.password_error,
            username_error => messages.username_error,
            username_value => messages.username_value.as_deref().unwrap_or(&current.user.username),
            account_username => &current.user.username,
            locked_minutes => messages.locked_minutes,
            preferences_error => messages.preferences_error,
            site_error => messages.site_error,
            site => context! {
                title => site_values.title,
                description => site_values.description,
                language => site_values.language,
                timezone => site_values.timezone,
            },
            current_locale => current.user.locale.as_deref().unwrap_or("auto"),
        },
    };
    let html = super::render_page(state, headers, page)?;
    Ok(csrf.attach((status, html).into_response()))
}
