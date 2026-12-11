//! Settings: the account (name, password, other sessions), the admin
//! language and colour mode, where alerts go, and the system facts with
//! the daily update check, one section at a time. What readers see of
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
use crate::render::i18n::Locale;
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
        // Its form posts to the section's own address.
        .route("/admin/settings/alerts", get(show_alerts).post(save_alerts))
        .route(
            "/admin/settings/alerts/test",
            get(to_alerts).post(send_test_alert),
        )
        .route("/admin/settings/system", get(show_system).post(save_system))
}

/// The sections, in menu order; the first one is shown on the index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Account,
    Appearance,
    Alerts,
    System,
}

impl Section {
    const ALL: [Section; 4] = [
        Section::Account,
        Section::Appearance,
        Section::Alerts,
        Section::System,
    ];

    fn id(self) -> &'static str {
        match self {
            Section::Account => "account",
            Section::Appearance => "appearance",
            Section::Alerts => "alerts",
            Section::System => "system",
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
            Section::Alerts => "settings.alerts",
            Section::System => "settings.system",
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
struct AlertsForm {
    email_enabled: Option<String>,
    #[serde(default)]
    email_to: String,
    telegram_enabled: Option<String>,
    #[serde(default)]
    telegram_chat: String,
    #[serde(default)]
    telegram_thread: String,
}

#[derive(Deserialize)]
struct SystemForm {
    update_check: Option<String>,
}

#[derive(Deserialize)]
struct Empty {}

/// The Alerts form's values, as typed (shown again after an error).
struct AlertsValues {
    email_enabled: bool,
    email_to: String,
    telegram_enabled: bool,
    telegram_chat: String,
    telegram_thread: String,
}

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
    alerts_error: Option<&'static str>,
    /// The Alerts form as typed, after an error.
    alerts_values: Option<AlertsValues>,
    /// Lines of the "Send test alert" result: (ok, text).
    test_results: Option<Vec<(bool, String)>>,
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

async fn show_alerts(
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
        Section::Alerts,
        false,
        messages,
    )
    .await
}

async fn show_system(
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
        Section::System,
        false,
        messages,
    )
    .await
}

async fn save_system(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<SystemForm>,
) -> Result<Response, AppError> {
    services::updates::set_enabled(&state.db, &current.user, form.update_check.is_some()).await?;
    Ok(Redirect::to("/admin/settings/system?saved=system").into_response())
}

fn saved_messages(saved: Option<&str>) -> Messages {
    let saved = match saved {
        Some("username") => Some("settings.saved_username"),
        Some("password") => Some("settings.saved_password"),
        Some("sessions") => Some("settings.saved_sessions"),
        Some("preferences") => Some("settings.saved_preferences"),
        Some("alerts") => Some("settings.saved_alerts"),
        Some("system") => Some("settings.saved_system"),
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

async fn to_alerts() -> Redirect {
    Redirect::to("/admin/settings/alerts")
}

async fn save_alerts(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<AlertsForm>,
) -> Result<Response, AppError> {
    let values = AlertsValues {
        email_enabled: form.email_enabled.is_some(),
        email_to: form.email_to,
        telegram_enabled: form.telegram_enabled.is_some(),
        telegram_chat: form.telegram_chat,
        telegram_thread: form.telegram_thread,
    };
    let input = services::alerts::AlertsInput {
        email_enabled: values.email_enabled,
        email_to: &values.email_to,
        telegram_enabled: values.telegram_enabled,
        telegram_chat: &values.telegram_chat,
        telegram_thread: &values.telegram_thread,
    };
    match services::alerts::save_alerts(&state.db, &current.user, &input).await {
        Ok(()) => Ok(Redirect::to("/admin/settings/alerts?saved=alerts").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                alerts_error: Some(key),
                alerts_values: Some(values),
                ..Messages::default()
            };
            render(
                &state,
                &headers,
                &current,
                &csrf,
                StatusCode::UNPROCESSABLE_ENTITY,
                Section::Alerts,
                false,
                messages,
            )
            .await
        }
    }
}

async fn send_test_alert(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let locale = super::locale_for(&headers, Some(&current));
    let parts = state.notify_parts();
    let (status, lines) =
        match services::alerts::send_test(&parts, &state.limiter, &current.user).await {
            Ok(results) if results.is_empty() => (
                StatusCode::OK,
                vec![(false, super::text(locale, "settings.alerts_test_none"))],
            ),
            Ok(results) => {
                let lines = results
                    .into_iter()
                    .map(|(channel, sent)| {
                        let name = channel.code();
                        match sent {
                            Ok(()) => (
                                true,
                                super::text(locale, &format!("settings.alerts_sent_{name}")),
                            ),
                            Err(err) => (
                                false,
                                super::text(locale, &format!("settings.alerts_failed_{name}"))
                                    .replace("{error}", &err),
                            ),
                        }
                    })
                    .collect();
                (StatusCode::OK, lines)
            }
            Err(ServiceError::Conflict("too_soon")) => (
                StatusCode::TOO_MANY_REQUESTS,
                vec![(false, super::text(locale, "settings.alerts_too_soon"))],
            ),
            Err(err) => return Err(err.into()),
        };
    let messages = Messages {
        test_results: Some(lines),
        ..Messages::default()
    };
    render(
        &state,
        &headers,
        &current,
        &csrf,
        status,
        Section::Alerts,
        false,
        messages,
    )
    .await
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
    let alerts = services::notifications::alert_settings(&state.db)
        .await
        .map_err(ServiceError::from)?;
    let email_configured = state.senders.email_configured();
    let telegram_configured = state.senders.telegram_configured();
    let mut on = Vec::new();
    if alerts.email_enabled && email_configured {
        on.push(super::text(locale, "settings.alerts_email"));
    }
    if alerts.telegram_enabled && telegram_configured {
        on.push("Telegram".to_string());
    }
    let alerts_summary = if on.is_empty() {
        super::text(locale, "settings.alerts_off")
    } else {
        on.join(" · ")
    };
    let system = system_context(state, locale).await?;
    let summaries = [
        format!("@{}", current.user.username),
        format!("{language} · {color_mode}"),
        alerts_summary,
        system.1,
    ];
    let system = system.0;
    let alert_values = messages.alerts_values.unwrap_or_else(|| AlertsValues {
        email_enabled: alerts.email_enabled,
        email_to: alerts.email_to.join(", "),
        telegram_enabled: alerts.telegram_enabled,
        telegram_chat: alerts.telegram_chat.clone(),
        telegram_thread: alerts.telegram_thread.clone(),
    });
    let test_results: Option<Vec<Value>> = messages.test_results.map(|lines| {
        lines
            .into_iter()
            .map(|(ok, text)| context! { ok => ok, text => text })
            .collect()
    });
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
            alerts_error => messages.alerts_error,
            alerts => context! {
                email_enabled => alert_values.email_enabled,
                email_to => alert_values.email_to,
                telegram_enabled => alert_values.telegram_enabled,
                telegram_chat => alert_values.telegram_chat,
                telegram_thread => alert_values.telegram_thread,
                email_configured => email_configured,
                telegram_configured => telegram_configured,
            },
            test_results => test_results,
            system => system,
        },
    };
    let html = super::render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

/// Settings › System: the facts (each with its environment variable),
/// the switch and the version row; and the phone list's summary
/// (`0.3.0 · split`, plus the newer version when there is one).
async fn system_context(state: &AppState, locale: Locale) -> Result<(Value, String), AppError> {
    use crate::config::DeployMode;
    use services::updates::{self, Status};

    let cfg = &state.cfg;
    let mode = match cfg.mode {
        DeployMode::Split => "split",
        DeployMode::Single => "single",
        DeployMode::Local => "local",
    };
    let mut hosts = Vec::new();
    let host = |label: &str, var: &str, value: &Option<String>| {
        value.as_ref().map(|value| {
            context! { label => super::text(locale, label), var => var, value => value }
        })
    };
    match cfg.mode {
        DeployMode::Split => {
            hosts.extend(host(
                "settings.system_blog",
                "PUBLIC_HOST",
                &cfg.public_host,
            ));
            hosts.extend(host("settings.system_admin", "ADMIN_HOST", &cfg.admin_host));
            hosts.extend(host("settings.system_pages", "PAGES_HOST", &cfg.pages_host));
        }
        DeployMode::Single => {
            hosts.extend(host(
                "settings.system_blog",
                "PUBLIC_HOST",
                &cfg.public_host,
            ));
        }
        DeployMode::Local => {}
    }
    let enabled = updates::enabled(&state.db)
        .await
        .map_err(ServiceError::from)?;
    let status = updates::status(&state.db)
        .await
        .map_err(ServiceError::from)?;
    let mut summary = format!("{} · {mode}", updates::VERSION);
    let status = match status {
        Status::Unchecked => context! { kind => "unchecked" },
        Status::Failed => context! { kind => "failed" },
        Status::UpToDate { checked_at } => {
            let site = services::settings::site(&state.db).await?;
            let local = site.timezone.to_datetime(checked_at);
            let time = match locale {
                Locale::Vi => local.strftime("%H:%M %d/%m/%Y").to_string(),
                _ => local.strftime("%Y-%m-%d %H:%M").to_string(),
            };
            context! { kind => "latest", time => time }
        }
        Status::Available { version, url } => {
            let more = super::text(locale, "settings.system_summary_available")
                .replace("{version}", &version);
            summary.push_str(&format!(" · {more}"));
            context! { kind => "available", version => version, url => url }
        }
    };
    let value = context! {
        version => updates::VERSION,
        mode => mode,
        hosts => hosts,
        data_dir => cfg.data_dir.to_string_lossy(),
        update_check => enabled,
        status => status,
    };
    Ok((value, summary))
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
