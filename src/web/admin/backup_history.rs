//! Storage › Backup history: the summary over the list and one row per
//! run.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use minijinja::{Value, context};

use super::backup_status::{destination_name, export_mb, relative_time, short_date};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::services;
use crate::services::backup::{self, connect};
use crate::web::extract::CurrentUser;

/// Why a run failed, in the admin's language: the text of a known code,
/// else the stored text (codes and redacted text only, never a secret).
pub(super) fn reason(locale: Locale, error: Option<&str>) -> String {
    match error {
        Some(code) if backup::ERROR_CODES.contains(&code) => {
            super::text(locale, &format!("backup.error.{code}"))
        }
        Some(text) if !text.is_empty() => text.to_string(),
        _ => super::text(locale, "backup.error.remote"),
    }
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
