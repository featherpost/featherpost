//! Settings › Alerts, Backup and System: the sections that run the blog,
//! open to those who manage settings or backups.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::{Value, context};
use serde::Deserialize;

use super::settings::{Empty, Messages, Section, render};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services::{self, ServiceError};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

#[derive(Deserialize)]
pub(super) struct AlertsForm {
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
pub(super) struct BackupForm {
    #[serde(default)]
    destination: String,
    every_hours: String,
    start: String,
    keep: String,
}

#[derive(Deserialize)]
pub(super) struct SystemForm {
    update_check: Option<String>,
}

/// The Alerts form's values, as typed (shown again after an error).
pub(super) struct AlertsValues {
    pub(super) email_enabled: bool,
    pub(super) email_to: String,
    pub(super) telegram_enabled: bool,
    pub(super) telegram_chat: String,
    pub(super) telegram_thread: String,
}

pub(super) async fn save_alerts(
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
        email_configured: state.senders.email_configured(),
        telegram_configured: state.senders.telegram_configured(),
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

pub(super) async fn send_test_alert(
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

pub(super) async fn save_backup(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<BackupForm>,
) -> Result<Response, AppError> {
    let input = services::backup::SettingsInput {
        destination: &form.destination,
        every_hours: &form.every_hours,
        start: &form.start,
        keep: &form.keep,
    };
    match services::backup::save_settings(&state.backup_parts(), &current.user, &input).await {
        Ok(outcome) if outcome.will_remove > 0 => Ok(Redirect::to(&format!(
            "/admin/settings/backup?saved=backup&remove={}",
            outcome.will_remove
        ))
        .into_response()),
        Ok(_) => Ok(Redirect::to("/admin/settings/backup?saved=backup").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                backup_error: Some(key),
                backup_values: Some(super::backup_status::FormValues {
                    destination: form.destination,
                    every_hours: form.every_hours,
                    start: form.start,
                    keep: form.keep,
                }),
                ..Messages::default()
            };
            render(
                &state,
                &headers,
                &current,
                &csrf,
                StatusCode::UNPROCESSABLE_ENTITY,
                Section::Backup,
                false,
                messages,
            )
            .await
        }
    }
}

pub(super) async fn save_system(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<SystemForm>,
) -> Result<Response, AppError> {
    services::updates::set_enabled(&state.db, &current.user, form.update_check.is_some()).await?;
    Ok(Redirect::to("/admin/settings/system?saved=system").into_response())
}

/// Settings › System: the facts (each with its environment variable),
/// the switch and the version row; and the phone list's summary
/// (`0.3.0 · split`, plus the newer version when there is one).
pub(super) async fn system_context(
    state: &AppState,
    locale: Locale,
) -> Result<(Value, String), AppError> {
    use crate::config::DeployMode;
    use services::updates::{self, Status};

    let cfg = &state.cfg;
    let mode = match cfg.mode {
        DeployMode::Split => "split",
        DeployMode::Single => "single",
        DeployMode::Local => "local",
    };
    let mut hosts = Vec::new();
    let host = |label: &str, value: &Option<String>| {
        value.as_ref().map(|value| {
            context! { label => super::text(locale, label), value => value }
        })
    };
    // Always there: without an address the portfolio cannot be published.
    let portfolio = || {
        let address = cfg.portfolio_address();
        context! {
            label => super::text(locale, "settings.system_portfolio"),
            value => address.unwrap_or_else(|| super::text(locale, "settings.system_none").to_string()),
        }
    };
    match cfg.mode {
        DeployMode::Split => {
            hosts.extend(host("settings.system_blog", &cfg.public_host));
            hosts.extend(host("settings.system_admin", &cfg.admin_host));
            hosts.extend(host("settings.system_pages", &cfg.pages_host));
            hosts.push(portfolio());
        }
        DeployMode::Single => {
            hosts.extend(host("settings.system_blog", &cfg.public_host));
            hosts.push(portfolio());
        }
        DeployMode::Local => {}
    }
    let enabled = updates::enabled(&state.db).await?;
    let status = updates::status(&state.db).await?;
    let mut summary = format!("{} · {mode}", updates::VERSION);
    let status = match status {
        Status::Unchecked => context! { kind => "unchecked" },
        Status::Failed => context! { kind => "failed" },
        Status::UpToDate { checked_at } => {
            let site = services::settings::site(&state.db).await?;
            let time = super::backup_status::local_time(locale, &site.timezone, checked_at);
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
