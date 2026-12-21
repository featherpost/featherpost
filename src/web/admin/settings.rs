//! Settings: the account (name, password, other sessions), the admin
//! language and colour mode, where alerts go, backups, and the system
//! facts with the daily update check, one section at a time. What readers
//! see of the blog lives in Blog (`blog.rs`).
//!
//! This file holds the routes, the sections and the page; the forms of
//! Account and Appearance are in `settings_account.rs`, those of Alerts,
//! Backup and System in `settings_admin.rs`.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use super::settings_account::{
    change_password, change_username, link_google, revoke_sessions, save_preferences, unlink_google,
};
use super::settings_admin::{
    AlertsValues, save_alerts, save_backup, save_system, send_test_alert, system_context,
};
use crate::app::AppState;
use crate::error::AppError;
use crate::security::permissions::Perm;
use crate::services::{self, user_identities};
use crate::web::extract::{CsrfToken, CurrentUser, PathParams};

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
        .route(
            "/admin/settings/account/google/link",
            get(to_account).post(link_google),
        )
        .route(
            "/admin/settings/account/google/unlink",
            get(to_account).post(unlink_google),
        )
}

/// Alerts and System; the caller gates them by `SettingsManage`.
pub(crate) fn admin_routes() -> Router<AppState> {
    Router::new()
        // Its form posts to the section's own address.
        .route("/admin/settings/alerts", get(show_alerts).post(save_alerts))
        .route(
            "/admin/settings/alerts/test",
            get(to_alerts).post(send_test_alert),
        )
        .route("/admin/settings/system", get(show_system).post(save_system))
        // The service refuses non-admins too: the admin 404, like the gate.
        .route(
            super::site_reset::RESET_PATH,
            get(super::site_reset::show).post(super::site_reset::reset),
        )
}

/// Settings › Backup, gated by `BackupManage` like the rest of the backup routes.
pub(crate) fn backup_routes() -> Router<AppState> {
    Router::new().route("/admin/settings/backup", get(show_backup).post(save_backup))
}

/// The sections, in menu order; the first one is shown on the index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Section {
    Account,
    Appearance,
    Alerts,
    Backup,
    System,
}

impl Section {
    const ALL: [Section; 5] = [
        Section::Account,
        Section::Appearance,
        Section::Alerts,
        Section::Backup,
        Section::System,
    ];

    fn id(self) -> &'static str {
        match self {
            Section::Account => "account",
            Section::Appearance => "appearance",
            Section::Alerts => "alerts",
            Section::Backup => "backup",
            Section::System => "system",
        }
    }

    /// What a user needs to open the section (`None`: every account).
    fn perm(self) -> Option<Perm> {
        match self {
            Section::Account | Section::Appearance => None,
            Section::Alerts | Section::System => Some(Perm::SettingsManage),
            Section::Backup => Some(Perm::BackupManage),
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
            Section::Backup => "settings.backup",
            Section::System => "settings.system",
        }
    }
}

#[derive(Deserialize)]
struct SavedQuery {
    saved: Option<String>,
    /// Backups the next success will remove (after a Backup save).
    remove: Option<String>,
    /// A Drive connect (Backup) or a Google link (Account) that failed.
    error: Option<String>,
    /// What "Back up now" did (Backup).
    notice: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Empty {}

/// Errors and notices shown on the settings page.
#[derive(Default)]
pub(super) struct Messages {
    pub(super) saved: Option<&'static str>,
    pub(super) password_error: Option<&'static str>,
    pub(super) username_error: Option<&'static str>,
    /// The account name typed in the rename form, shown again on error.
    pub(super) username_value: Option<String>,
    pub(super) locked_minutes: Option<u64>,
    pub(super) preferences_error: Option<&'static str>,
    pub(super) alerts_error: Option<&'static str>,
    /// The Alerts form as typed, after an error.
    pub(super) alerts_values: Option<AlertsValues>,
    /// Lines of the "Send test alert" result: (ok, text).
    pub(super) test_results: Option<Vec<(bool, String)>>,
    /// Fills `{count}` in the saved message.
    pub(super) saved_count: Option<u32>,
    /// Why linking Google failed (Account), a catalog key.
    pub(super) google_error: Option<&'static str>,
    /// The Backup section's `?error=` and `?notice=` codes.
    pub(super) backup_error_code: Option<String>,
    pub(super) backup_notice_code: Option<String>,
    /// The Backup form's error (a catalog key).
    pub(super) backup_error: Option<&'static str>,
    /// The Backup form as typed, after an error.
    pub(super) backup_values: Option<super::backup_status::FormValues>,
}

async fn show_index(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<SavedQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let messages = saved_messages(&query);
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
    if let Some(perm) = section.perm() {
        services::access::require(&current.user, perm)?;
    }
    let messages = saved_messages(&query);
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
    let messages = saved_messages(&query);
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
    let messages = saved_messages(&query);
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

async fn show_backup(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<SavedQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let messages = saved_messages(&query);
    render(
        &state,
        &headers,
        &current,
        &csrf,
        StatusCode::OK,
        Section::Backup,
        false,
        messages,
    )
    .await
}

fn saved_messages(query: &SavedQuery) -> Messages {
    let remove = query
        .remove
        .as_deref()
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| *n > 0);
    let saved = match query.saved.as_deref() {
        Some("username") => Some("settings.saved_username"),
        Some("password") => Some("settings.saved_password"),
        Some("sessions") => Some("settings.saved_sessions"),
        Some("preferences") => Some("settings.saved_preferences"),
        Some("alerts") => Some("settings.saved_alerts"),
        Some("system") => Some("settings.saved_system"),
        Some("reset") => Some("settings.saved_reset"),
        Some("backup") if remove.is_some() => Some("settings.saved_backup_remove"),
        Some("backup") => Some("settings.saved_backup"),
        Some("drive_connected") => Some("settings.saved_drive_connected"),
        Some("drive_disconnected") => Some("settings.saved_drive_disconnected"),
        Some("google_linked") => Some("settings.saved_google_linked"),
        Some("google_unlinked") => Some("settings.saved_google_unlinked"),
        _ => None,
    };
    let google_error = match query.error.as_deref() {
        Some("google_taken") => Some("settings.google_error_taken"),
        Some("google_already_linked") => Some("settings.google_error_already_linked"),
        _ => None,
    };
    Messages {
        saved,
        saved_count: remove,
        google_error,
        backup_error_code: query.error.clone(),
        backup_notice_code: query.notice.clone(),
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
/// The Settings page with `section` shown. `index` is the bare
/// `/admin/settings`, where phones show the list of sections instead.
#[allow(clippy::too_many_arguments)]
pub(super) async fn render(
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
    // The admin-only sections' data is read only for those who may open
    // them: a failure there must not take down an author's Account page.
    let may = |perm: Perm| services::access::can(&current.user, perm);
    let alerts = if may(Perm::SettingsManage) {
        services::notifications::alert_settings(&state.db).await?
    } else {
        services::notifications::AlertSettings::default()
    };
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
    // Only Settings › Backup needs the backup status; elsewhere a failure
    // to read it leaves its line in the phone list empty.
    let backup_context = if may(Perm::BackupManage) {
        super::backup_status::section_context(state, headers, locale, messages.backup_values).await
    } else {
        Ok((Value::from(()), String::new()))
    };
    let (backup, backup_summary) = match backup_context {
        Ok(found) => found,
        Err(err) if section != Section::Backup => {
            tracing::warn!(?err, "cannot read the backup status");
            (Value::from(()), String::new())
        }
        Err(err) => return Err(err),
    };
    let backup_message = super::backup_status::message(
        locale,
        messages.backup_error_code.as_deref(),
        messages.backup_notice_code.as_deref(),
    )
    .map(|(is_error, text)| context! { is_error => is_error, text => text });
    let system = if may(Perm::SettingsManage) {
        system_context(state, locale).await?
    } else {
        (Value::from(()), String::new())
    };
    let summaries = [
        format!("@{}", current.user.username),
        format!("{language} · {color_mode}"),
        alerts_summary,
        backup_summary,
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
    // Only the sections the account may open.
    let sections: Vec<Value> = Section::ALL
        .iter()
        .zip(summaries)
        .filter(|(s, _)| {
            s.perm()
                .is_none_or(|perm| services::access::can(&current.user, perm))
        })
        .map(|(s, summary)| {
            super::section_entry(s.id(), &super::text(locale, s.title_key()), summary)
        })
        .collect();
    let may_manage_users = services::access::can(&current.user, Perm::UserManage);
    let google = if section == Section::Account {
        let identity = user_identities::identity_of(&state.db, current.user.id).await?;
        context! {
            unavailable => super::google::unavailable(state, headers),
            email => identity.map(|i| i.email),
            error => messages.google_error,
            locked_minutes => messages.google_error.and(messages.locked_minutes),
        }
    } else {
        Value::from(())
    };
    let page = super::Page {
        template: "settings.html",
        active: "settings",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            base => Value::from_safe_string("/admin/settings".to_string()),
            sections => sections,
            current => section.id(),
            may_manage_users => may_manage_users,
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
            saved_count => messages.saved_count,
            backup => backup,
            backup_message => backup_message,
            backup_error => messages.backup_error,
            system => system,
            may_reset => services::access::require_admin(&current.user).is_ok(),
            google => google,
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
