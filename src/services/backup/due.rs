//! Whether a scheduled run or the restore check is due (the stored side of
//! [`super::schedule`], which is pure).

use jiff::Timestamp;

use super::{BackupParts, LAST_CHECK_AT_KEY, LAST_SCHEDULED_AT_KEY, schedule, settings};
use crate::db::Db;
use crate::repo;

/// Time between restore checks.
pub const CHECK_EVERY: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 7);

/// Whether a scheduled slot is due at `now`: the last slot at or before
/// `now`, in the site time zone, came after the last scheduled attempt.
/// With no attempt yet, it is.
pub async fn scheduled_due(parts: &BackupParts<'_>, now: Timestamp) -> anyhow::Result<bool> {
    let chosen = settings(parts.db).await?;
    let site = crate::services::settings::site(parts.db).await?;
    let slot = schedule::previous_slot(now, &site.timezone, chosen.every_hours, chosen.start);
    let last: Option<String> = repo::settings::get(&parts.db.read, LAST_SCHEDULED_AT_KEY).await?;
    Ok(last
        .and_then(|t| t.parse::<Timestamp>().ok())
        .is_none_or(|last| slot > last))
}

/// Remember that a scheduled run started at `now`.
pub async fn record_scheduled_attempt(db: &Db, now: Timestamp) -> anyhow::Result<()> {
    repo::settings::set(&db.write, LAST_SCHEDULED_AT_KEY, &crate::db::timestamp(now)).await
}

/// Whether the restore check is due: none yet, or the last one is at
/// least [`CHECK_EVERY`] before `now`.
pub async fn check_due(db: &Db, now: Timestamp) -> anyhow::Result<bool> {
    let last: Option<String> = repo::settings::get(&db.read, LAST_CHECK_AT_KEY).await?;
    Ok(last
        .and_then(|t| t.parse::<Timestamp>().ok())
        .is_none_or(|last| now.duration_since(last) >= CHECK_EVERY))
}
