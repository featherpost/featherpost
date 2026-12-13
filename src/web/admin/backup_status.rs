//! The backup status as the admin shows it: Settings › Backup, the
//! Storage page's Backup card, the dashboard's tile, and the notices of the
//! backup actions.

use axum::http::HeaderMap;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use minijinja::{Value, context};

use super::backup::{SECTION, host};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::services;
use crate::services::backup::connect;
use crate::services::backup::remote::drive;
use crate::services::backup::{self, Destination, schedule};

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
pub(super) fn relative_time(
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
pub(super) fn short_date(locale: Locale, tz: &TimeZone, at: Timestamp) -> String {
    let local = tz.to_datetime(at);
    match locale {
        Locale::Vi => local.strftime("%d/%m").to_string(),
        _ => local.strftime("%b %-d").to_string(),
    }
}

/// A destination's name in the admin.
pub(super) fn destination_name(locale: Locale, d: Destination) -> String {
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
/// Megabytes as the page's poller counts them (rounded, like its size text).
pub(super) fn export_mb(bytes: u64) -> u64 {
    (bytes + 500_000) / 1_000_000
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
