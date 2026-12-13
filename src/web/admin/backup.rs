//! Backups by hand: connect and disconnect Google Drive (Settings ›
//! Backup), "Back up now", and the progress of a run as JSON.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::security::oauth_state::{OAUTH_TTL_SECS, sign_oauth, verify_oauth};
use crate::security::tokens::constant_time_eq;
use crate::services;
use crate::services::backup::connect::{self, redirect_uri};
use crate::services::backup::remote::drive;
use crate::services::backup::{self, Destination, schedule};
use crate::web::cookies;
use crate::web::extract::{CsrfForm, CurrentUser};

/// Where every Drive answer goes back to.
const SECTION: &str = "/admin/settings/backup";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/settings/backup/drive/connect",
            get(to_section).post(start),
        )
        .route(
            "/admin/settings/backup/drive/disconnect",
            get(to_section).post(disconnect),
        )
        .route("/admin/backup/run", get(progress).post(run_now))
}

/// Google's redirect back, on its own so [`super::routes`] can clear the
/// OAuth cookie outside the permission gate: every answer drops it, the
/// refused 404 included.
pub(crate) fn callback_routes() -> Router<AppState> {
    Router::new().route(connect::CALLBACK_PATH, get(callback))
}

#[derive(Deserialize)]
struct Empty {}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    /// Set by Google when the owner said no.
    error: Option<String>,
}

async fn to_section() -> Redirect {
    Redirect::to(SECTION)
}

/// Back to the section with `?error=<code>`.
fn failed(code: &str) -> Redirect {
    Redirect::to(&format!("{SECTION}?error={code}"))
}

fn host(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::HOST).and_then(|v| v.to_str().ok())
}

fn unix_now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// `POST …/drive/connect`: send the browser to Google's consent page, with
/// the state and PKCE verifier in a signed cookie for 10 minutes.
async fn start(
    State(state): State<AppState>,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let parts = state.backup_parts();
    let Some(redirect) = redirect_uri(&parts, host(&headers)) else {
        return Ok(failed("drive_redirect").into_response());
    };
    let started = match connect::start_connect(&parts, &redirect) {
        Ok(started) => started,
        Err(err) => return Ok(failed(err.code()).into_response()),
    };
    let value = sign_oauth(
        &state.preview_key,
        &started.state,
        &started.verifier,
        unix_now() + OAUTH_TTL_SECS,
    );
    let mut res = Redirect::to(&started.url).into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        cookies::drive_oauth_cookie(state.cfg.mode, &value, OAUTH_TTL_SECS),
    );
    Ok(res)
}

/// `GET …/drive/callback`: Google's redirect back. The state must match
/// the signed cookie; the code is then traded and the connection saved.
/// Every answer goes back to the section (the cookie is cleared by the
/// layer of [`callback_routes`]); the code and tokens are never shown.
async fn callback(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let parts = state.backup_parts();
    let signed = cookies::read(&headers, cookies::DRIVE_OAUTH)
        .and_then(|value| verify_oauth(&state.preview_key, &value, unix_now()));
    let checked = match (&signed, query.state.as_deref()) {
        (Some((expected, verifier)), Some(got)) if constant_time_eq(expected, got) => {
            Some(verifier.as_str())
        }
        _ => None,
    };
    let to = match (checked, query.error.as_deref(), query.code.as_deref()) {
        (None, _, _) => failed("drive_state"),
        (Some(_), Some(_), _) => failed("drive_denied"),
        (Some(_), None, None) => failed("drive_state"),
        (Some(verifier), None, Some(code)) => match redirect_uri(&parts, host(&headers)) {
            None => failed("drive_redirect"),
            Some(redirect) => {
                let now = jiff::Timestamp::now();
                let finished = connect::connect_detached(
                    state.clone(),
                    current.user.clone(),
                    code.to_owned(),
                    verifier.to_owned(),
                    redirect,
                    now,
                )
                .await;
                match finished {
                    Ok(()) => Redirect::to(&format!("{SECTION}?saved=drive_connected")),
                    Err(backup::BackupError::NotFound) => return Err(AppError::NotFound),
                    Err(err) => {
                        tracing::warn!(code = err.code(), "Google Drive connect failed");
                        failed(err.code())
                    }
                }
            }
        },
    };
    Ok(to.into_response())
}

/// `POST …/drive/disconnect`.
async fn disconnect(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    connect::disconnect_detached(state.clone(), current.user.clone()).await?;
    Ok(Redirect::to(&format!("{SECTION}?saved=drive_disconnected")).into_response())
}

/// The pages "Back up now" may return to (its `return_to` field); any
/// other value goes back to the section. Never a URL from the form as is.
const RETURN_TO: [&str; 4] = [
    "/admin/storage",
    "/admin/storage/backups",
    SECTION,
    "/admin",
];

#[derive(Deserialize)]
struct RunForm {
    return_to: Option<String>,
}

/// `POST /admin/backup/run`: "Back up now". The backup job runs it; the
/// page it came from says whether it started, was refused, or must wait.
async fn run_now(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<RunForm>,
) -> Result<Response, AppError> {
    let back = RETURN_TO
        .into_iter()
        .find(|page| form.return_to.as_deref() == Some(*page))
        .unwrap_or(SECTION);
    let asked = connect::request_run(&state.backup_parts(), &state.limiter, &current.user).await?;
    Ok(Redirect::to(&format!("{back}?notice={}", asked.code())).into_response())
}

/// `GET /admin/backup/run`: `{running, bytes_sent, started_at, kind}`.
async fn progress(State(state): State<AppState>) -> Result<Response, AppError> {
    let progress = connect::progress(&state.backup_parts())
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(progress).into_response())
}

/// The Settings › Backup form as typed, shown again after an error.
pub(super) struct FormValues {
    pub destination: String,
    pub every_hours: String,
    pub start: String,
    pub keep: String,
}

/// `HH:MM dd/mm/yyyy` (Vietnamese) or `yyyy-mm-dd HH:MM` in `tz`.
pub(super) fn local_time(locale: Locale, tz: &TimeZone, at: Timestamp) -> String {
    let local = tz.to_datetime(at);
    match locale {
        Locale::Vi => local.strftime("%H:%M %d/%m/%Y").to_string(),
        _ => local.strftime("%Y-%m-%d %H:%M").to_string(),
    }
}

/// When something happened (`past`) or will happen, as the status line
/// says it: "hôm nay 09:02", "hôm qua 21:00", "15:00" (a run later today),
/// "ngày mai 03:00", else "08/12 03:00".
fn relative_time(
    locale: Locale,
    tz: &TimeZone,
    at: Timestamp,
    now: Timestamp,
    past: bool,
) -> String {
    let local = tz.to_datetime(at);
    let today = tz.to_datetime(now).date();
    let time = local.strftime("%H:%M").to_string();
    let date = local.date();
    let key = if date == today {
        if !past {
            return time;
        }
        "settings.backup_today"
    } else if today.yesterday().is_ok_and(|d| d == date) {
        "settings.backup_yesterday"
    } else if today.tomorrow().is_ok_and(|d| d == date) {
        "settings.backup_tomorrow"
    } else {
        return format!("{} {time}", short_date(locale, tz, at));
    };
    super::text(locale, key).replace("{time}", &time)
}

/// "08/12" (Vietnamese) or "Dec 8".
fn short_date(locale: Locale, tz: &TimeZone, at: Timestamp) -> String {
    let local = tz.to_datetime(at);
    match locale {
        Locale::Vi => local.strftime("%d/%m").to_string(),
        _ => local.strftime("%b %-d").to_string(),
    }
}

/// A destination's name in the admin.
fn destination_name(locale: Locale, d: Destination) -> String {
    match d {
        Destination::Drive => "Google Drive".to_string(),
        Destination::S3 => super::text(locale, "settings.backup_s3"),
    }
}

/// Settings › Backup for the template, and the one-line summary of the
/// phone list ("Google Drive · mỗi 6 giờ từ 03:00").
pub(super) async fn section_context(
    state: &AppState,
    headers: &HeaderMap,
    locale: Locale,
    typed: Option<FormValues>,
) -> Result<(Value, String), AppError> {
    let parts = state.backup_parts();
    let now = Timestamp::now();
    let status = backup::status(&parts, now, host(headers))
        .await
        .map_err(AppError::Internal)?;
    let site = services::settings::site(&state.db).await?;
    let usable = backup::usable(&parts);
    let start = status.start.strftime("%H:%M").to_string();
    let summary = match status.destination {
        Some(d) => format!(
            "{} · {}",
            destination_name(locale, d),
            super::text(locale, "settings.backup_summary")
                .replace("{n}", &status.every_hours.to_string())
                .replace("{start}", &start)
        ),
        None => super::text(locale, "settings.backup_summary_none"),
    };
    let times = schedule::slots_for_day(status.every_hours, status.start)
        .iter()
        .map(|t| t.strftime("%H:%M").to_string())
        .collect::<Vec<_>>()
        .join(" · ");

    let tz = &site.timezone;
    let mut line = Vec::new();
    let last = status
        .last_success_at
        .map(|at| relative_time(locale, tz, at, now, true));
    match &last {
        Some(when) => {
            line.push(super::text(locale, "settings.backup_last_success").replace("{time}", when))
        }
        None => line.push(super::text(
            locale,
            if status.destination.is_some() {
                "settings.backup_none_yet"
            } else {
                "settings.backup_none_yet_connect"
            },
        )),
    }
    if let Some(at) = status.next_run_at {
        let when = relative_time(locale, tz, at, now, false);
        line.push(super::text(locale, "settings.backup_next").replace("{time}", &when));
    }
    let check = status.last_check.as_ref().map(|(at, ok)| {
        let date = at
            .parse::<Timestamp>()
            .map(|at| short_date(locale, tz, at))
            .unwrap_or_default();
        let result = super::text(
            locale,
            if *ok {
                "settings.backup_check_ok"
            } else {
                "settings.backup_check_failed"
            },
        );
        (date, result)
    });
    if let Some((date, result)) = &check {
        line.push(
            super::text(locale, "settings.backup_last_check")
                .replace("{time}", date)
                .replace("{result}", result),
        );
    }
    let running = status.running.as_ref().map(|(_, sent)| {
        super::text(locale, "settings.backup_running")
            .replace("{size}", &i18n::format_bytes(locale, *sent))
    });
    let s3 = state.cfg.backup.s3.as_ref().map(|s3| {
        context! {
            host => s3.endpoint.host_str().unwrap_or_default(),
            bucket => &s3.bucket,
        }
    });
    let typed = typed.unwrap_or_else(|| FormValues {
        destination: status.destination.map_or("", Destination::code).to_string(),
        every_hours: status.every_hours.to_string(),
        start: start.clone(),
        keep: status.keep.to_string(),
    });
    let value = context! {
        destination => typed.destination,
        every_hours => typed.every_hours,
        start => typed.start,
        keep => typed.keep,
        every_options => backup::EVERY_HOURS.map(|n| n.to_string()),
        keep_options => backup::KEEP.map(|n| n.to_string()),
        times => times,
        zone => &site.timezone_name,
        google_configured => status.google_configured,
        drive_usable => usable.contains(&Destination::Drive),
        drive_redirect_ok => status.drive_redirect_ok,
        connected_email => status.connected_email,
        folder => drive::FOLDER_NAME,
        s3 => s3,
        s3_usable => usable.contains(&Destination::S3),
        encrypted => status.encrypted,
        can_run => status.destination.is_some(),
        running => running,
        status_line => line.join(" · "),
        // The phone's rows.
        last => last,
        check => check.map(|(date, result)| super::text(locale, "settings.backup_check_row")
            .replace("{time}", &date)
            .replace("{result}", &result)),
        place => if status.destination == Some(Destination::S3) { "s3" } else { "drive" },
    };
    Ok((value, summary))
}

/// The message for the section's `?error=` (a Drive connect that failed)
/// or `?notice=` ("Back up now"): `(is_error, text)`. Unknown codes show
/// nothing.
pub(super) fn message(
    locale: Locale,
    error: Option<&str>,
    notice: Option<&str>,
) -> Option<(bool, String)> {
    if let Some(code) = error {
        let text = match code {
            "drive_state" | "drive_denied" | "drive_redirect" => {
                super::text(locale, &format!("settings.backup_error_{code}"))
            }
            code if backup::ERROR_CODES.contains(&code) => {
                super::text(locale, "settings.backup_error_connect").replace(
                    "{reason}",
                    &super::text(locale, &format!("backup.error.{code}")),
                )
            }
            _ => return None,
        };
        return Some((true, text));
    }
    let (is_error, key) = match notice? {
        "started" => (false, "settings.backup_notice_started"),
        "too_soon" => (true, "settings.backup_notice_too_soon"),
        "busy" => (true, "settings.backup_notice_busy"),
        "no_destination" => (true, "settings.backup_notice_no_destination"),
        _ => return None,
    };
    Some((is_error, super::text(locale, key)))
}

/// Where the Storage card's "Hướng dẫn" (guide) points: the backup section
/// of the install guide.
const GUIDE_URL: &str = "https://github.com/featherpost/featherpost#google-sign-in-and-drive";

/// Why a run failed, in the admin's language: the text of a known code,
/// else the stored text (codes and redacted text only, never a secret).
fn reason(locale: Locale, error: Option<&str>) -> String {
    match error {
        Some(code) if backup::ERROR_CODES.contains(&code) => {
            super::text(locale, &format!("backup.error.{code}"))
        }
        Some(text) if !text.is_empty() => text.to_string(),
        _ => super::text(locale, "backup.error.remote"),
    }
}

/// The Storage page's Backup card.
pub(super) async fn card_context(state: &AppState, locale: Locale) -> anyhow::Result<Value> {
    let parts = state.backup_parts();
    let now = Timestamp::now();
    let status = backup::status(&parts, now, None).await?;
    let progress = connect::progress(&parts).await?;
    let Some(destination) = status.destination else {
        return Ok(context! { none => true, running => false, guide => GUIDE_URL });
    };
    let site = services::settings::site(&state.db).await?;
    let tz = &site.timezone;
    let start = status.start.strftime("%H:%M").to_string();
    let check = status.last_check.as_ref().map(|(at, ok)| {
        context! {
            date => at
                .parse::<Timestamp>()
                .map(|at| short_date(locale, tz, at))
                .unwrap_or_default(),
            ok => *ok,
        }
    });
    Ok(context! {
        none => false,
        destination => destination_name(locale, destination),
        schedule => super::text(locale, "settings.backup_summary")
            .replace("{n}", &status.every_hours.to_string())
            .replace("{start}", &start),
        every => status.every_hours,
        encrypted => status.encrypted,
        last => status.last_success_at.map(|at| relative_time(locale, tz, at, now, false)),
        last_size => i18n::format_bytes(locale, status.last_success_bytes.max(0) as u64),
        next => status.next_run_at.map(|at| relative_time(locale, tz, at, now, false)),
        check => check,
        running => progress.running,
        sent => i18n::format_bytes(locale, progress.bytes_sent),
        exporting => progress.kind.as_deref() == Some("export"),
        mb => export_mb(progress.bytes_sent),
    })
}

/// How long a run took: "18 giây", "2 phút", "1 giờ 5 phút".
fn took(locale: Locale, secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        return super::text(locale, "storage.history_seconds").replace("{n}", &secs.to_string());
    }
    let minutes = (secs + 30) / 60;
    if minutes < 60 {
        return super::text(locale, "storage.history_minutes").replace("{n}", &minutes.to_string());
    }
    super::text(locale, "storage.history_hours")
        .replace("{h}", &(minutes / 60).to_string())
        .replace("{m}", &(minutes % 60).to_string())
}

/// Megabytes as the page's poller counts them (rounded, like its size text).
fn export_mb(bytes: u64) -> u64 {
    (bytes + 500_000) / 1_000_000
}

/// A stored count with the locale's digit grouping (`3.204`).
fn count(locale: Locale, n: i64) -> String {
    i18n::group_digits(locale, n.max(0) as u64)
}

/// One history row for the template.
fn history_row(locale: Locale, tz: &TimeZone, entry: &backup::HistoryRun, sent: u64) -> Value {
    let run = &entry.run;
    let check = run.kind == "restore_check";
    let kind = match (run.kind.as_str(), &entry.by) {
        ("manual", Some(by)) => {
            super::text(locale, "storage.history_kind_manual_by").replace("{user}", by)
        }
        ("manual", None) => super::text(locale, "storage.history_kind_manual"),
        ("restore_check", _) => super::text(locale, "storage.history_kind_check"),
        ("export", _) => super::text(locale, "storage.history_kind_export"),
        _ => super::text(locale, "storage.history_kind_scheduled"),
    };
    let (tone, result) = match (run.status.as_str(), check) {
        ("running", _) => ("", "storage.history_running"),
        ("success", false) => ("ok", "storage.history_success"),
        ("success", true) => ("ok", "storage.history_passed"),
        ("skipped", _) => ("", "storage.history_skipped"),
        (_, false) => ("danger", "storage.history_error"),
        (_, true) => ("danger", "storage.history_check_failed"),
    };
    let stamp = run
        .stamp
        .as_deref()
        .map(|s| backup::alerts::stamp_text(s, tz))
        .unwrap_or_default();
    let export = run.kind == "export";
    let details = match (run.status.as_str(), check) {
        ("running", _) if export => super::text(locale, "storage.backup_exporting")
            .replace("{mb}", &export_mb(sent).to_string()),
        ("running", _) => super::text(locale, "settings.backup_running")
            .replace("{size}", &i18n::format_bytes(locale, sent)),
        ("success", true) => {
            super::text(locale, "storage.history_checked").replace("{stamp}", &stamp)
        }
        ("interrupted", _) => super::text(locale, "storage.history_interrupted"),
        ("success", false) if export => {
            let mut text = super::text(locale, "storage.history_export_files")
                .replace(
                    "{size}",
                    &i18n::format_bytes(locale, run.bytes_sent.max(0) as u64),
                )
                .replace("{n}", &count(locale, run.files_new));
            // A dropped file is not sent later: the copy simply lacks it.
            if run.files_dropped > 0 {
                text.push_str(". ");
                text.push_str(
                    &super::text(locale, "storage.history_export_dropped")
                        .replace("{n}", &count(locale, run.files_dropped)),
                );
            }
            text
        }
        ("failed", false)
            if export && run.error.as_deref() == Some(backup::BackupError::Cancelled.code()) =>
        {
            super::text(locale, "storage.history_cancelled")
        }
        (_, true) => super::text(locale, "storage.history_check_error")
            .replace("{stamp}", &stamp)
            .replace("{reason}", &reason(locale, run.error.as_deref())),
        ("success", false) => {
            let size = i18n::format_bytes(locale, run.bytes_sent.max(0) as u64);
            let key = if run.files_new > 0 {
                "storage.history_sent_files"
            } else {
                "storage.history_sent"
            };
            let mut text = super::text(locale, key)
                .replace("{size}", &size)
                .replace("{n}", &count(locale, run.files_new));
            if run.removed > 0 {
                text.push_str(
                    &super::text(locale, "storage.history_removed")
                        .replace("{n}", &count(locale, run.removed))
                        .replace(
                            "{size}",
                            &i18n::format_bytes(locale, run.freed_bytes.max(0) as u64),
                        ),
                );
            }
            if run.files_dropped > 0 {
                text.push_str(if text.ends_with('.') { " " } else { ". " });
                text.push_str(
                    &super::text(locale, "storage.history_dropped")
                        .replace("{n}", &count(locale, run.files_dropped)),
                );
            }
            text
        }
        ("skipped", _) => super::text(locale, "storage.history_no_change"),
        _ => format!("{}.", reason(locale, run.error.as_deref())),
    };
    let started = run.started_at.parse::<Timestamp>().ok();
    let finished = run
        .finished_at
        .as_deref()
        .and_then(|t| t.parse::<Timestamp>().ok());
    let took = match (started, finished, run.status.as_str()) {
        (_, _, "skipped" | "running") => None,
        (Some(a), Some(b), _) => Some(took(locale, b.as_second() - a.as_second())),
        _ => None,
    };
    let when = started
        .map(|at| {
            format!(
                "{} {}",
                short_date(locale, tz, at),
                tz.to_datetime(at).strftime("%H:%M")
            )
        })
        .unwrap_or_default();
    context! {
        when => when,
        at => &run.started_at,
        kind => kind,
        tone => tone,
        result => result,
        details => details,
        running => run.status == "running",
        took => took,
    }
}

/// Storage › Backup history: the summary, one page of runs and the pager.
pub(super) async fn history_context(
    state: &AppState,
    current: &CurrentUser,
    locale: Locale,
    page: u32,
) -> Result<Value, AppError> {
    let parts = state.backup_parts();
    let now = Timestamp::now();
    let status = backup::status(&parts, now, None)
        .await
        .map_err(AppError::Internal)?;
    let progress = connect::progress(&parts)
        .await
        .map_err(AppError::Internal)?;
    let site = services::settings::site(&state.db).await?;
    let tz = &site.timezone;
    let mut page = page.max(1);
    let (mut runs, total) = backup::history(&state.db, &current.user, page).await?;
    let per_page = i64::from(backup::HISTORY_PER_PAGE);
    let pages = (total + per_page - 1) / per_page;
    // Past the end: the last page.
    if pages > 0 && i64::from(page) > pages {
        page = u32::try_from(pages).unwrap_or(u32::MAX);
        runs = backup::history(&state.db, &current.user, page).await?.0;
    }
    let rows: Vec<Value> = runs
        .iter()
        .map(|run| history_row(locale, tz, run, progress.bytes_sent))
        .collect();
    let link = |n: u32| format!("/admin/storage/backups?page={n}");
    Ok(context! {
        destination => status.destination.map(|d| destination_name(locale, d)),
        used => i18n::format_bytes(locale, status.remote_bytes.max(0) as u64),
        kept => status.backups_kept,
        next => status.next_run_at.map(|at| relative_time(locale, tz, at, now, false)),
        can_run => status.destination.is_some() && !progress.running,
        running => progress.running,
        rows => rows,
        prev_url => (page > 1).then(|| link(page - 1)),
        next_url => (i64::from(page) < pages).then(|| link(page + 1)),
        page => page,
        pages => pages,
    })
}

/// The dashboard's "Latest backup" tile.
pub(super) fn tile_context(
    locale: Locale,
    tz: &TimeZone,
    tile: &services::dashboard::BackupTile,
    now: Timestamp,
) -> Value {
    let Some(destination) = tile.destination else {
        return context! {
            href => SECTION,
            danger => true,
            value => super::text(locale, "dashboard.backup_none"),
            note => super::text(locale, "dashboard.backup_none_note"),
        };
    };
    let mut note = destination_name(locale, destination);
    if let Some(at) = tile.next_run_at {
        note.push_str(" · ");
        note.push_str(
            &super::text(locale, "settings.backup_next")
                .replace("{time}", &relative_time(locale, tz, at, now, false)),
        );
    }
    let (danger, value) = match (tile.failed_at, tile.last_success_at) {
        (Some(at), _) => (
            true,
            super::text(locale, "dashboard.backup_failed")
                .replace("{time}", &relative_time(locale, tz, at, now, false)),
        ),
        (None, Some(at)) => (false, relative_time(locale, tz, at, now, false)),
        (None, None) => (false, super::text(locale, "dashboard.backup_never")),
    };
    context! {
        href => "/admin/storage/backups",
        danger => danger,
        value => value,
        note => note,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_times_are_relative_to_today() {
        let tz = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        // 2026-12-12 10:00 in Ho Chi Minh City.
        let now: Timestamp = "2026-12-12T03:00:00Z".parse().unwrap();
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        let vi = Locale::Vi;
        assert_eq!(
            relative_time(vi, &tz, at("2026-12-12T02:02:00Z"), now, true),
            "hôm nay 09:02"
        );
        assert_eq!(
            relative_time(vi, &tz, at("2026-12-12T08:00:00Z"), now, false),
            "15:00"
        );
        assert_eq!(
            relative_time(vi, &tz, at("2026-12-11T14:00:00Z"), now, true),
            "hôm qua 21:00"
        );
        assert_eq!(
            relative_time(vi, &tz, at("2026-12-12T20:00:00Z"), now, false),
            "ngày mai 03:00"
        );
        assert_eq!(
            relative_time(vi, &tz, at("2026-12-07T20:00:00Z"), now, true),
            "08/12 03:00"
        );
        assert_eq!(
            short_date(Locale::En, &tz, at("2026-12-07T20:00:00Z")),
            "Dec 8"
        );
    }
}
