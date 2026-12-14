//! The disk alert rule, and the upload gate that runs it.

use super::{DiskUsage, Level, Snapshot, StorageParts, cached, level, read_disk, store};
use crate::repo;
use crate::services::ServiceError;
use crate::services::notifications::{self, Channels, Severity};

/// The setting holding the last level notified (or stored silently).
pub const ALERT_LEVEL_KEY: &str = "alert_disk_level";
/// The setting holding when the last disk notice was raised (RFC 3339).
pub const ALERT_SENT_AT_KEY: &str = "alert_disk_sent_at";
/// The setting saying whether the last disk notice went out by email or
/// Telegram (`"1"`) or only in the admin (`"0"`).
pub const ALERT_EXTERNAL_KEY: &str = "alert_disk_external";

/// How long a downward change (and a climb back to warning right after a
/// back-to-normal notice) is held back.
pub const ALERT_HOLD: jiff::SignedDuration = jiff::SignedDuration::from_hours(6);

/// What the disk alert rule does with a measured level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertDecision {
    /// Nothing changes.
    Stay,
    /// Store the level without a notice (the first measurement, at `ok`).
    Store,
    /// Raise a `disk.level` notice and store the level; `external` sends it
    /// to email / Telegram too.
    Notify { external: bool },
}

/// The disk alert rule (pure).
///
/// - Nothing stored: `ok` is stored silently, any other level notifies.
/// - Up: notify now. One exception stops a 79.9 ↔ 80 % flutter: climbing
///   back to warning less than [`ALERT_HOLD`] after a back-to-normal notice
///   waits until that window has passed (critical and blocked never wait).
/// - Down: notify when the new level is `ok` (back to normal) or
///   [`ALERT_HOLD`] has passed since the last notice; otherwise stay, so the
///   stored level is kept.
/// - `external` when the level is warning or higher, or for the
///   back-to-normal notice after a notice that went out externally.
pub fn decide(
    stored: Option<Level>,
    sent_at: Option<jiff::Timestamp>,
    last_external: bool,
    now: jiff::Timestamp,
    measured: Level,
) -> AlertDecision {
    let held = sent_at.is_some_and(|sent| now.duration_since(sent) < ALERT_HOLD);
    let notify = AlertDecision::Notify {
        external: measured >= Level::Warning || last_external,
    };
    match stored {
        None if measured == Level::Ok => AlertDecision::Store,
        None => notify,
        Some(stored) if stored == measured => AlertDecision::Stay,
        Some(stored) if measured > stored => {
            if stored == Level::Ok && measured == Level::Warning && held {
                AlertDecision::Stay
            } else {
                notify
            }
        }
        Some(_) if measured == Level::Ok || !held => notify,
        Some(_) => AlertDecision::Stay,
    }
}

/// The stored alert state: level, when the last notice was raised, and
/// whether it went out externally. A database failure is an error; a
/// stored value that does not decode reads as missing.
async fn alert_state(tx: &mut sqlx::SqliteConnection) -> anyhow::Result<AlertState> {
    async fn text(tx: &mut sqlx::SqliteConnection, key: &str) -> anyhow::Result<Option<String>> {
        let raw = repo::settings::get_raw(&mut *tx, key).await?;
        Ok(raw.and_then(|raw| serde_json::from_str::<String>(&raw).ok()))
    }
    let level = text(tx, ALERT_LEVEL_KEY).await?;
    let sent_at = text(tx, ALERT_SENT_AT_KEY).await?;
    let external = text(tx, ALERT_EXTERNAL_KEY).await?;
    Ok(AlertState {
        level: level.as_deref().and_then(Level::from_code),
        sent_at: sent_at.and_then(|at| at.parse().ok()),
        external: external.as_deref() == Some("1"),
    })
}

/// The disk alert state kept in the settings.
struct AlertState {
    level: Option<Level>,
    sent_at: Option<jiff::Timestamp>,
    external: bool,
}

/// Run the disk alert rule for `measured` (read as `usage`): one evaluator
/// at a time (`alert_lock`); a notice and the stored state it changes are
/// written in one transaction. The sender is woken after an external
/// notice.
pub async fn evaluate_alert(
    parts: &StorageParts<'_>,
    channels: Channels,
    measured: Level,
    usage: DiskUsage,
) -> anyhow::Result<()> {
    let _one = parts.alert_lock.lock().await;
    let mut tx = parts.db.write.begin().await?;
    let state = alert_state(&mut tx).await?;
    let now = jiff::Timestamp::now();
    match decide(state.level, state.sent_at, state.external, now, measured) {
        AlertDecision::Stay => return Ok(()),
        AlertDecision::Store => {
            repo::settings::set(&mut *tx, ALERT_LEVEL_KEY, measured.code()).await?;
            tx.commit().await?;
        }
        AlertDecision::Notify { external } => {
            repo::settings::set(&mut *tx, ALERT_LEVEL_KEY, measured.code()).await?;
            repo::settings::set(&mut *tx, ALERT_SENT_AT_KEY, &crate::db::timestamp(now)).await?;
            let flag = if external { "1" } else { "0" };
            repo::settings::set(&mut *tx, ALERT_EXTERNAL_KEY, flag).await?;
            let severity = match measured {
                Level::Ok => Severity::Info,
                Level::Warning => Severity::Warning,
                Level::Critical | Level::Blocked => Severity::Critical,
            };
            let params = serde_json::json!({
                "level": measured.code(),
                "percent": usage.percent(),
                "free": usage.free,
            });
            notifications::raise(
                &mut tx,
                "disk.level",
                severity,
                &params,
                None,
                external,
                &channels,
            )
            .await?;
            tx.commit().await?;
            if external {
                parts.wake.notify_one();
            }
        }
    }
    Ok(())
}

/// The upload gate: read the disk now. When its level differs from the
/// cached snapshot, the cached disk reading and level are updated (the
/// parts are kept) and the alert rule runs. At [`Level::Blocked`] the
/// upload is refused. A disk that cannot be read, or an alert that cannot
/// be stored, is logged and does not refuse anything by itself.
pub async fn check_upload(parts: &StorageParts<'_>) -> Result<(), ServiceError> {
    let usage = match read_disk(parts) {
        Ok(usage) => usage,
        Err(err) => {
            tracing::warn!(error = %err, "upload gate: cannot read the data disk");
            return Ok(());
        }
    };
    let measured = level(&usage);
    let cached = cached(parts).await;
    if cached.as_ref().map(|snap| snap.level) != Some(measured) {
        let snap = Snapshot {
            disk: usage,
            level: measured,
            orphans: cached.as_ref().and_then(|snap| snap.orphans),
            parts: cached.and_then(|snap| snap.parts),
            measured_at: jiff::Timestamp::now().to_string(),
        };
        if let Err(err) = store(parts, snap).await {
            tracing::warn!(error = %format!("{err:#}"), "upload gate: cannot store the reading");
        }
        let alert = async {
            let channels = notifications::channels(parts.db, parts.senders).await?;
            evaluate_alert(parts, channels, measured, usage).await
        };
        if let Err(err) = alert.await {
            tracing::warn!(error = %format!("{err:#}"), "upload gate: disk alert failed");
        }
    }
    if measured == Level::Blocked {
        return Err(ServiceError::DiskFull {
            percent: usage.percent(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(minutes: i64) -> jiff::Timestamp {
        jiff::Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_mins(minutes)
    }

    #[test]
    fn the_alert_rule_table() {
        use AlertDecision::{Notify, Stay, Store};
        use Level::{Critical, Ok, Warning};
        let now = t(24 * 60);
        let ago = |hours: i64| Some(t(24 * 60 - hours * 60));
        let cases = [
            ("none + ok", None, None, false, Ok, Store),
            (
                "none + warning",
                None,
                None,
                false,
                Warning,
                Notify { external: true },
            ),
            (
                "warning → critical",
                Some(Warning),
                ago(1),
                true,
                Critical,
                Notify { external: true },
            ),
            (
                "critical → warning, 2 h",
                Some(Critical),
                ago(2),
                true,
                Warning,
                Stay,
            ),
            (
                "critical → warning, 7 h",
                Some(Critical),
                ago(7),
                true,
                Warning,
                Notify { external: true },
            ),
            (
                "warning → ok, external",
                Some(Warning),
                ago(1),
                true,
                Ok,
                Notify { external: true },
            ),
            (
                "warning → ok, not external",
                Some(Warning),
                ago(1),
                false,
                Ok,
                Notify { external: false },
            ),
            ("same level", Some(Warning), ago(1), true, Warning, Stay),
        ];
        for (label, stored, sent_at, external, measured, want) in cases {
            assert_eq!(
                decide(stored, sent_at, external, now, measured),
                want,
                "{label}"
            );
        }
    }

    /// Applies the rule like `evaluate_alert` does; returns the notices.
    fn run(steps: &[(i64, Level)]) -> usize {
        let (mut stored, mut sent_at, mut external) = (None, None, false);
        let mut notices = 0;
        for &(minutes, measured) in steps {
            match decide(stored, sent_at, external, t(minutes), measured) {
                AlertDecision::Stay => {}
                AlertDecision::Store => stored = Some(measured),
                AlertDecision::Notify { external: ext } => {
                    stored = Some(measured);
                    sent_at = Some(t(minutes));
                    external = ext;
                    notices += 1;
                }
            }
        }
        notices
    }

    #[test]
    fn a_flutter_at_80_percent_sends_two_notices() {
        use Level::{Ok, Warning};
        // Up, then back to normal; the next climb and fall are held back.
        assert_eq!(
            run(&[(0, Ok), (5, Warning), (10, Ok), (20, Warning), (30, Ok)]),
            2
        );
        // Every 10 minutes for 5 hours: still two.
        let steps: Vec<(i64, Level)> = (0..30)
            .map(|i| (i * 10, if i % 2 == 1 { Warning } else { Ok }))
            .collect();
        assert_eq!(run(&steps), 2);
    }

    #[test]
    fn a_flutter_at_90_percent_sends_one_notice() {
        use Level::{Critical, Warning};
        let steps: Vec<(i64, Level)> = (0..30)
            .map(|i| (i * 10, if i % 2 == 1 { Critical } else { Warning }))
            .collect();
        // The first warning, then the climb to critical; the falls wait.
        assert_eq!(run(&steps), 2);
    }

    #[test]
    fn a_climb_to_warning_waits_after_back_to_normal_but_critical_does_not() {
        use Level::{Critical, Ok, Warning};
        assert_eq!(run(&[(0, Warning), (10, Ok), (20, Critical)]), 3);
        // After the window the warning is sent.
        assert_eq!(
            run(&[
                (0, Warning),
                (10, Ok),
                (20, Warning),
                (6 * 60 + 11, Warning)
            ]),
            3
        );
    }
}
