//! The run history: one run, the Storage › Backup history page, and its
//! upkeep.

use crate::db::Db;
use crate::repo;
use crate::repo::backups::RunRow;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access};

/// How long finished backup runs are kept.
pub const RUNS_KEEP: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 90);

/// Delete the backup runs older than [`RUNS_KEEP`]; returns how many.
pub async fn purge_old_runs(db: &Db, now: jiff::Timestamp) -> anyhow::Result<u64> {
    repo::backups::purge_runs_before(&db.write, &crate::db::timestamp(now - RUNS_KEEP)).await
}

/// One backup run.
pub async fn run_row(db: &Db, id: i64) -> anyhow::Result<Option<RunRow>> {
    repo::backups::run_by_id(&db.read, id).await
}

/// Runs per page of Storage › Backup history.
pub const HISTORY_PER_PAGE: u32 = 50;

/// A run of the history, with the username of who started it by hand.
#[derive(Debug)]
pub struct HistoryRun {
    pub run: RunRow,
    pub by: Option<String>,
}

/// One page (from 1) of the backup history, newest first, and the number
/// of runs in all.
pub async fn history(
    db: &Db,
    actor: &User,
    page: u32,
) -> Result<(Vec<HistoryRun>, i64), ServiceError> {
    access::require(actor, Perm::BackupManage)?;
    let (runs, total) = repo::backups::runs_page(db, page, HISTORY_PER_PAGE).await?;
    let mut names: std::collections::HashMap<i64, Option<String>> =
        std::collections::HashMap::new();
    let mut out = Vec::with_capacity(runs.len());
    for run in runs {
        let by = match run.started_by {
            Some(id) => match names.entry(id) {
                std::collections::hash_map::Entry::Occupied(known) => known.get().clone(),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    let user = repo::users::find_by_id(&db.read, id).await?;
                    slot.insert(user.map(|u| u.username)).clone()
                }
            },
            None => None,
        };
        out.push(HistoryRun { run, by });
    }
    Ok((out, total))
}
