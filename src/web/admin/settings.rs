//! Settings: the account (name, password, other sessions), the admin
//! language and colour mode, where alerts go, backups, and the system
//! facts with the daily update check, one section at a time. What readers
//! see of the blog lives in Blog (`blog.rs`).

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
use crate::security::oauth_state::FlowPurpose;
use crate::security::permissions::Perm;
use crate::services::{self, ServiceError, google_accounts};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams, PeerAddr};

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
}

/// Settings › Backup, gated by `BackupManage` like the rest of the backup routes.
pub(crate) fn backup_routes() -> Router<AppState> {
    Router::new().route("/admin/settings/backup", get(show_backup).post(save_backup))
}

/// The sections, in menu order; the first one is shown on the index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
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
struct BackupForm {
    #[serde(default)]
    destination: String,
    every_hours: String,
    start: String,
    keep: String,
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
    /// Fills `{count}` in the saved message.
    saved_count: Option<u32>,
    /// Why linking Google failed (Account), a catalog key.
    google_error: Option<&'static str>,
    /// The Backup section's `?error=` and `?notice=` codes.
    backup_error_code: Option<String>,
    backup_notice_code: Option<String>,
    /// The Backup form's error (a catalog key).
    backup_error: Option<&'static str>,
    /// The Backup form as typed, after an error.
    backup_values: Option<super::backup::FormValues>,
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

async fn save_backup(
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
                backup_values: Some(super::backup::FormValues {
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

async fn save_system(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<SystemForm>,
) -> Result<Response, AppError> {
    services::updates::set_enabled(&state.db, &current.user, form.update_check.is_some()).await?;
    Ok(Redirect::to("/admin/settings/system?saved=system").into_response())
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

#[derive(Deserialize)]
struct GooglePasswordForm {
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
async fn link_google(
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
async fn unlink_google(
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
    let to = match google_accounts::unlink(&state.db, &current.user, jiff::Timestamp::now()).await {
        Ok(()) => "/admin/settings/account?saved=google_unlinked",
        // Nothing linked (a second click): nothing was removed, nothing to say.
        Err(ServiceError::NotFound) => "/admin/settings/account",
        Err(err) => return Err(err.into()),
    };
    Ok(Redirect::to(to).into_response())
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
    // The admin-only sections' data is read only for those who may open
    // them: a failure there must not take down an author's Account page.
    let may = |perm: Perm| services::access::can(&current.user, perm);
    let alerts = if may(Perm::SettingsManage) {
        services::notifications::alert_settings(&state.db)
            .await
            .map_err(ServiceError::from)?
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
        super::backup::section_context(state, headers, locale, messages.backup_values).await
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
    let backup_message = super::backup::message(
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
        let identity = google_accounts::identity_of(&state.db, current.user.id).await?;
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
            google => google,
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
            let time = super::backup::local_time(locale, &site.timezone, checked_at);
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
