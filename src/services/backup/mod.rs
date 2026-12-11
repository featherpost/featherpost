//! Backups: the parts the rest of the app calls (the change counter and the
//! run history upkeep).

use crate::db::Db;
use crate::repo;

/// How long finished backup runs are kept.
pub const RUNS_KEEP: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 90);

/// Count a change the content triggers cannot see, such as files removed
/// without a row change.
pub async fn note_change(db: &Db) -> anyhow::Result<()> {
    repo::backups::bump_content(&db.write).await
}

/// Delete the backup runs older than [`RUNS_KEEP`]; returns how many.
pub async fn purge_old_runs(db: &Db, now: jiff::Timestamp) -> anyhow::Result<u64> {
    repo::backups::purge_runs_before(&db.write, &crate::db::timestamp(now - RUNS_KEEP)).await
}
