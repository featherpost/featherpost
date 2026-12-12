//! The backup notifications (spec "Alerts"): a failed run, the restore
//! check, the staleness alert and the "no backup place" notice. The job
//! calls them; the runner and the check raise nothing themselves.

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use super::check::CheckOutcome;
use super::run::{LAST_GOOD_AT_KEY, STALE_NOTIFIED_KEY};
use super::{BackupParts, CONFIGURED_AT_KEY, UNSET_NOTIFIED_KEY};
use crate::repo;
use crate::repo::backups::RunRow;
use crate::services::notifications::{self, Severity};

/// How long without a good run before the staleness alert.
pub const STALE_AFTER: SignedDuration = SignedDuration::from_hours(24);

/// Failure codes the owner fixes in Settings › Backup: critical, and the
/// notification links there.
pub const AUTH_CODES: [&str; 2] = ["drive_unauthorized", "passphrase"];

/// Raise `backup.failed` for a failed run. It is sent outside unless the
/// previous scheduled run also failed with the same `code` (a revoked
/// Drive would otherwise alert at every slot); the admin always gets it.
pub async fn notify_failure(
    parts: &BackupParts<'_>,
    run: &RunRow,
    code: &str,
) -> anyhow::Result<()> {
    let previous = repo::backups::previous_run(&parts.db.read, "scheduled", run.id).await?;
    let repeated =
        previous.is_some_and(|p| p.status == "failed" && p.error.as_deref() == Some(code));
    let severity = if AUTH_CODES.contains(&code) {
        Severity::Critical
    } else {
        Severity::Warning
    };
    let tz = site_tz(parts).await?;
    let time = run
        .started_at
        .parse::<Timestamp>()
        .map(|at| tz.to_datetime(at).strftime("%H:%M").to_string())
        .unwrap_or_default();
    let params = json!({ "run_id": run.id, "time": time, "code": code });
    raise(parts, "backup.failed", severity, &params, !repeated, None).await
}

/// Raise `backup.check_ok` (info, admin only) or `backup.check_failed`
/// (critical, sent outside) for a finished restore check.
pub async fn notify_check(parts: &BackupParts<'_>, outcome: &CheckOutcome) -> anyhow::Result<()> {
    let tz = site_tz(parts).await?;
    let stamp = stamp_text(&outcome.stamp, &tz);
    let mut params = json!({ "run_id": outcome.run_id, "stamp": stamp });
    if let Some(code) = outcome.code {
        params["code"] = Value::from(code);
    }
    if outcome.ok {
        raise(
            parts,
            "backup.check_ok",
            Severity::Info,
            &params,
            false,
            None,
        )
        .await
    } else {
        let kind = "backup.check_failed";
        raise(parts, kind, Severity::Critical, &params, true, None).await
    }
}

/// Raise `backup.stale` once when a destination is usable and the last
/// good run (or, before any, the time a destination became usable) is
/// more than [`STALE_AFTER`] before `now`. The next good run clears the
/// flag. Returns whether it was raised.
pub async fn notify_stale(parts: &BackupParts<'_>, now: Timestamp) -> anyhow::Result<bool> {
    if super::active(parts).await?.is_none() {
        return Ok(false);
    }
    let found: std::collections::HashMap<String, Value> = repo::settings::get_many(
        &parts.db.read,
        &[LAST_GOOD_AT_KEY, CONFIGURED_AT_KEY, STALE_NOTIFIED_KEY],
    )
    .await?;
    if found.contains_key(STALE_NOTIFIED_KEY) {
        return Ok(false);
    }
    let at = |key: &str| {
        found
            .get(key)
            .and_then(Value::as_str)
            .and_then(|t| t.parse::<Timestamp>().ok())
    };
    let Some(base) = at(LAST_GOOD_AT_KEY).or_else(|| at(CONFIGURED_AT_KEY)) else {
        return Ok(false);
    };
    if now.duration_since(base) <= STALE_AFTER {
        return Ok(false);
    }
    let params = json!({});
    let flag = Some(STALE_NOTIFIED_KEY);
    raise(
        parts,
        "backup.stale",
        Severity::Warning,
        &params,
        true,
        flag,
    )
    .await?;
    Ok(true)
}

/// Raise `backup.unconfigured` (info, admin only) the first time the job
/// finds no usable destination. Returns whether it was raised.
pub async fn notify_unconfigured(parts: &BackupParts<'_>) -> anyhow::Result<bool> {
    if repo::settings::get_raw(&parts.db.read, UNSET_NOTIFIED_KEY)
        .await?
        .is_some()
    {
        return Ok(false);
    }
    let params = json!({});
    let flag = Some(UNSET_NOTIFIED_KEY);
    raise(
        parts,
        "backup.unconfigured",
        Severity::Info,
        &params,
        false,
        flag,
    )
    .await?;
    Ok(true)
}

async fn site_tz(parts: &BackupParts<'_>) -> anyhow::Result<TimeZone> {
    Ok(crate::services::settings::site(parts.db).await?.timezone)
}

/// A backup stamp (`20261208T200000Z`) as `08/12 03:00` in `tz`; the
/// stamp itself when it does not parse.
pub fn stamp_text(stamp: &str, tz: &TimeZone) -> String {
    jiff::civil::DateTime::strptime("%Y%m%dT%H%M%SZ", stamp)
        .and_then(|utc| TimeZone::UTC.to_timestamp(utc))
        .map(|at| tz.to_datetime(at).strftime("%d/%m %H:%M").to_string())
        .unwrap_or_else(|_| stamp.to_string())
}

/// Record the notification (and set `flag`, if any) in one transaction;
/// wake the sender when deliveries were queued.
async fn raise(
    parts: &BackupParts<'_>,
    kind: &str,
    severity: Severity,
    params: &Value,
    external: bool,
    flag: Option<&str>,
) -> anyhow::Result<()> {
    let channels = notifications::channels(parts.db, parts.notify.senders).await?;
    let mut tx = parts.db.write.begin().await?;
    notifications::raise(&mut tx, kind, severity, params, None, external, &channels).await?;
    if let Some(key) = flag {
        repo::settings::set(&mut *tx, key, &true).await?;
    }
    tx.commit().await?;
    if external {
        parts.notify.wake.notify_one();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_read_in_the_site_zone() {
        let tz = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        assert_eq!(stamp_text("20261207T200000Z", &tz), "08/12 03:00");
        assert_eq!(stamp_text("nope", &tz), "nope");
    }
}
