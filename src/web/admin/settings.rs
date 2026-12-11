//! Settings: the account (name, password, other sessions) and the admin
//! language and colour mode, one section at a time. What readers see of
//! the blog lives in Blog (`blog.rs`).

use std::time::Instant;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::services::{self, ServiceError};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/settings", get(show_index))
        .route("/admin/settings/{section}", get(show_section))
        // A GET on a form's address (a reload after an error) goes to its section.
        .route(
            "/admin/settings/username",
            get(to_account).post(change_username),
        )
        .route(
            "/admin/settings/password",
            get(to_account).post(change_password),
        )
        .route(
            "/admin/settings/sessions",
            get(to_account).post(revoke_sessions),
        )
        .route(
            "/admin/settings/preferences",
            get(to_appearance).post(save_preferences),
        )
}

/// The sections, in menu order; the first one is shown on the index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Account,
    Appearance,
}

impl Section {
    const ALL: [Section; 2] = [Section::Account, Section::Appearance];

    fn id(self) -> &'static str {
        match self {
            Section::Account => "account",
            Section::Appearance => "appearance",
        }
    }

    fn from_id(id: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| s.id() == id)
    }

    /// Catalog key of the section's title.
    fn title_key(self) -> &'static str {
        match self {
            Section::Account => "settings.account",
            Section::Appearance => "settings.appearance",
        }
    }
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
}

async fn show_index(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<SavedQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let messages = saved_messages(query.saved.as_deref());
    render(
        &state,
        &headers,
        &current,
        &csrf,
        StatusCode::OK,
        Section::Account,
        true,
        messages,
    )
    .await
}

async fn show_section(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<String>,
    Query(query): Query<SavedQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let section = Section::from_id(&id).ok_or(AppError::NotFound)?;
    let messages = saved_messages(query.saved.as_deref());
    render(
        &state,
        &headers,
        &current,
        &csrf,
        StatusCode::OK,
        section,
        false,
        messages,
    )
    .await
}

fn saved_messages(saved: Option<&str>) -> Messages {
    let saved = match saved {
        Some("username") => Some("settings.saved_username"),
        Some("password") => Some("settings.saved_password"),
        Some("sessions") => Some("settings.saved_sessions"),
        Some("preferences") => Some("settings.saved_preferences"),
        _ => None,
    };
    Messages {
        saved,
        ..Messages::default()
    }
}

async fn to_account() -> Redirect {
    Redirect::to("/admin/settings/account")
}

async fn to_appearance() -> Redirect {
    Redirect::to("/admin/settings/appearance")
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

async fn revoke_sessions(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    services::auth::revoke_other_sessions(&state.db, current.user.id, &current.token).await?;
    Ok(Redirect::to("/admin/settings/account?saved=sessions").into_response())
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

/// The Settings page with `section` shown. `index` is the bare
/// `/admin/settings`, where phones show the list of sections instead.
#[allow(clippy::too_many_arguments)]
async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    section: Section,
    index: bool,
    messages: Messages,
) -> Result<Response, AppError> {
    let locale = super::locale_for(headers, Some(current));
    let current_locale = current.user.locale.as_deref().unwrap_or("auto");
    let language = match current_locale {
        "auto" => super::text(locale, "settings.locale_auto"),
        code => super::language_name(code).to_string(),
    };
    let color_mode = super::text(
        locale,
        &format!("settings.color_{}", current.user.color_mode),
    );
    let summaries = [
        format!("@{}", current.user.username),
        format!("{language} · {color_mode}"),
    ];
    let sections: Vec<Value> = Section::ALL
        .iter()
        .zip(summaries)
        .map(|(s, summary)| {
            super::section_entry(s.id(), &super::text(locale, s.title_key()), summary)
        })
        .collect();
    let page = super::Page {
        template: "settings.html",
        active: "settings",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            base => Value::from_safe_string("/admin/settings".to_string()),
            sections => sections,
            current => section.id(),
            current_title => super::text(locale, section.title_key()),
            index => index,
            saved => messages.saved,
            password_error => messages.password_error,
            username_error => messages.username_error,
            username_value => messages.username_value.as_deref().unwrap_or(&current.user.username),
            account_username => &current.user.username,
            locked_minutes => messages.locked_minutes,
            preferences_error => messages.preferences_error,
            current_locale => current_locale,
        },
    };
    let html = super::render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

/// `512 B`, `24 KB`, `1.4 MB`.
pub(crate) fn size_label(bytes: u64) -> String {
    const KB: u64 = 1024;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < KB * KB {
        format!("{} KB", (bytes + KB / 2) / KB)
    } else {
        format!("{:.1} MB", bytes as f64 / (KB * KB) as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_labels() {
        assert_eq!(size_label(512), "512 B");
        assert_eq!(size_label(24 * 1024 + 100), "24 KB");
        assert_eq!(size_label(1536 * 1024), "1.5 MB");
    }

    #[test]
    fn sections_round_trip_their_ids() {
        for section in Section::ALL {
            assert_eq!(Section::from_id(section.id()), Some(section));
        }
        assert_eq!(Section::from_id("site"), None);
    }
}
