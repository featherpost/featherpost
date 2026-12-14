//! A run: started from a confirm, worked through one item at a time by
//! the runner (`jobs::cleanup`), finished with its audit entry and
//! notification; interrupted at start-up when left running.

use anyhow::Context;
use serde::Serialize;
use serde_json::json;

use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::notifications::{self, Channels, Severity};
use crate::services::users::User;

use super::tool::Tool;
use super::{AUDIT_MAX, CleanupSource, ITEMS_INVALID_KEY, PREVIEW_MAX, RECENT, RUNNING_CODE};
use super::{orphans, recompress, revisions, trash, unused, vacuum};

/// What acting on one item did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Done, giving back `freed` bytes.
    Done { freed: u64 },
    /// It no longer qualifies: left alone and counted.
    Skipped,
}

/// A run, for the Storage page and its poller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunView {
    pub id: i64,
    /// The stored code (`vacuum`, `unused_images`, …).
    pub tool: String,
    /// `running`, `done`, `failed` or `interrupted`.
    pub status: String,
    pub total: u64,
    pub done: u64,
    pub skipped: u64,
    pub freed_bytes: u64,
    pub error: Option<String>,
}

impl From<repo::cleanup::Run> for RunView {
    fn from(run: repo::cleanup::Run) -> Self {
        let n = |v: i64| u64::try_from(v).unwrap_or(0);
        Self {
            id: run.id,
            tool: run.tool,
            status: run.status,
            total: n(run.total),
            done: n(run.done),
            skipped: n(run.skipped),
            freed_bytes: n(run.freed_bytes),
            error: run.error,
        }
    }
}

/// Start a run of `tool` on `keys` (the ticked items, at most
/// [`PREVIEW_MAX`]; repeats are dropped) and wake the runner.
///
/// - `NotFound`: a view-only tool or one not built yet.
/// - `InvalidInput("storage.items_invalid")`: no key, too many, or (Orphan
///   files) a key that is not a path below `media/` or `pages/`.
/// - `Refused { key }`: the tool cannot run now (the database is too big
///   to compact, or the disk has no room for it).
/// - `Conflict("cleanup_running")`: another run is active.
/// - `BackupRunning`: a backup run is going; cleanups wait their turn.
pub async fn start(
    state: &impl CleanupSource,
    actor: &User,
    tool: Tool,
    keys: Vec<String>,
) -> Result<i64, ServiceError> {
    access::require(actor, Perm::StorageManage)?;
    if !tool.is_built() || tool.view_only() {
        return Err(ServiceError::NotFound);
    }
    if keys.is_empty() || keys.len() > PREVIEW_MAX {
        return Err(ServiceError::InvalidInput(ITEMS_INVALID_KEY));
    }
    let mut seen = std::collections::HashSet::new();
    let keys: Vec<String> = keys
        .into_iter()
        .filter(|k| seen.insert(k.clone()))
        .collect();
    if tool == Tool::Orphans && !keys.iter().all(|k| orphans::valid_key(k)) {
        return Err(ServiceError::InvalidInput(ITEMS_INVALID_KEY));
    }
    if tool == Tool::Vacuum
        && let Some(key) = vacuum::refusal(state).await?
    {
        return Err(ServiceError::Refused { key, detail: None });
    }
    let parts = state.cleanup_parts();
    let total = i64::try_from(keys.len()).unwrap_or(i64::MAX);
    // Backups and cleanups take turns (a pack may be reading a file a
    // cleanup deletes); one transaction on the single write connection, so
    // a backup cannot start between the check and the insert.
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    if repo::backups::running_run(&mut *tx).await?.is_some() {
        return Err(ServiceError::BackupRunning);
    }
    let id =
        repo::cleanup::insert_running(&mut *tx, tool.code(), &json!(keys), total, Some(actor.id))
            .await?
            .ok_or(ServiceError::Conflict(RUNNING_CODE))?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.wake.notify_one();
    Ok(id)
}

/// Act on one confirmed item of `tool`, checking it again first, on
/// behalf of user `actor` (the run's starter; audited where the action
/// audits itself, as a purge does).
pub async fn run_one(
    state: &impl CleanupSource,
    tool: Tool,
    key: &str,
    actor: Option<i64>,
) -> anyhow::Result<Outcome> {
    match tool {
        Tool::UnusedImages => unused::run_one(state, key).await,
        Tool::Trash => trash::run_one(state, key, actor).await,
        Tool::Revisions => revisions::run_one(state, key).await,
        Tool::Recompress => recompress::run_one(state, key, actor).await,
        Tool::Orphans => orphans::run_one(state, key).await,
        Tool::Vacuum => vacuum::run_one(state, key).await,
        other => anyhow::bail!("the {} tool cannot run", other.code()),
    }
}

/// The running run, else the last one that finished within [`RECENT`].
pub async fn current(db: &Db) -> Result<Option<RunView>, crate::services::ServiceError> {
    if let Some(run) = repo::cleanup::running(&db.read).await? {
        return Ok(Some(run.into()));
    }
    let since = crate::db::timestamp(jiff::Timestamp::now() - RECENT);
    Ok(repo::cleanup::finished_since(&db.read, &since)
        .await?
        .map(RunView::from))
}

/// Mark the runs left `running` `interrupted` (at start-up, before the
/// runner starts); returns how many.
pub async fn interrupt_running(db: &Db) -> anyhow::Result<u64> {
    repo::cleanup::interrupt_running(&db.write).await
}

/// The running run as the runner works on it.
#[derive(Clone, Debug)]
pub struct Claimed {
    pub id: i64,
    pub tool: Tool,
    pub keys: Vec<String>,
    pub started_by: Option<i64>,
    pub done: u64,
    pub skipped: u64,
    pub freed: u64,
}

impl Claimed {
    /// The keys not handled yet.
    pub fn remaining(&self) -> &[String] {
        let handled = usize::try_from(self.done + self.skipped).unwrap_or(usize::MAX);
        self.keys.get(handled..).unwrap_or_default()
    }

    /// Count one item.
    pub fn record(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Done { freed } => {
                self.done += 1;
                self.freed = self.freed.saturating_add(freed);
            }
            Outcome::Skipped => self.skipped += 1,
        }
    }
}

/// The running run, if any, ready for the runner. A row whose tool or
/// items cannot be read is failed and `None` is returned.
pub async fn claim(db: &Db) -> anyhow::Result<Option<Claimed>> {
    let Some(run) = repo::cleanup::running(&db.read).await? else {
        return Ok(None);
    };
    let tool = Tool::from_code(&run.tool);
    let keys = serde_json::from_str::<Vec<String>>(&run.items).ok();
    let (Some(tool), Some(keys)) = (tool, keys) else {
        repo::cleanup::finish(&db.write, run.id, "failed", Some("unreadable run")).await?;
        return Ok(None);
    };
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    Ok(Some(Claimed {
        id: run.id,
        tool,
        keys,
        started_by: run.started_by,
        done: n(run.done),
        skipped: n(run.skipped),
        freed: n(run.freed_bytes),
    }))
}

/// Store the progress of `run`.
pub async fn save_progress(db: &Db, run: &Claimed) -> anyhow::Result<()> {
    let n = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    repo::cleanup::set_progress(&db.write, run.id, n(run.done), n(run.skipped), n(run.freed)).await
}

/// Mark run `id` `failed` with `error`, nothing else: the runner's last
/// resort when the run could not be ended normally, so the tools are not
/// locked until a restart.
pub async fn close_failed(db: &Db, id: i64, error: &str) -> anyhow::Result<()> {
    repo::cleanup::finish(&db.write, id, "failed", Some(error)).await?;
    Ok(())
}

/// End `run`: `failed` with `error` (a [`Failure`] code or plain text,
/// see [`failure_text`]), else `done`. In one transaction: the row, one
/// audit entry `storage.<tool>` (counts, freed bytes, the first
/// [`AUDIT_MAX`] keys) and the `cleanup.finished` notification (a warning
/// with the `error` param when it failed). Then the page cache is cleared when the tool changed
/// content.
pub async fn finish(
    state: &impl CleanupSource,
    run: &Claimed,
    error: Option<&str>,
) -> anyhow::Result<()> {
    let parts = state.cleanup_parts();
    let status = if error.is_some() { "failed" } else { "done" };
    let mut tx = parts.db.write.begin().await?;
    let n = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    repo::cleanup::set_progress(&mut *tx, run.id, n(run.done), n(run.skipped), n(run.freed))
        .await?;
    if !repo::cleanup::finish(&mut *tx, run.id, status, error).await? {
        // Marked interrupted meanwhile: nothing more to record.
        return Ok(());
    }
    let listed: Vec<&String> = run.keys.iter().take(AUDIT_MAX).collect();
    let detail = json!({
        "run": run.id,
        "status": status,
        "total": run.keys.len(),
        "done": run.done,
        "skipped": run.skipped,
        "freed_bytes": run.freed,
        "items": listed,
        "items_more": run.keys.len().saturating_sub(AUDIT_MAX),
    });
    let action = format!("storage.{}", run.tool.code());
    repo::audit::insert(
        &mut *tx,
        run.started_by,
        &action,
        Some(&run.id.to_string()),
        &detail,
    )
    .await
    .context("cannot audit the cleanup run")?;
    let severity = if error.is_some() {
        Severity::Warning
    } else {
        Severity::Info
    };
    let mut params = json!({
        "tool": run.tool.code(),
        "done": run.done,
        "skipped": run.skipped,
        "freed": run.freed,
        "status": status,
    });
    if let Some(error) = error {
        params["error"] = json!(error);
    }
    notifications::raise(
        &mut tx,
        "cleanup.finished",
        severity,
        &params,
        None,
        false,
        &Channels::default(),
    )
    .await?;
    tx.commit().await?;
    if run.tool.changes_content() && run.done > 0 {
        parts.pages.clear_pages();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claimed_run_resumes_after_the_handled_keys() {
        let mut run = Claimed {
            id: 1,
            tool: Tool::Trash,
            keys: vec!["a".into(), "b".into(), "c".into()],
            started_by: None,
            done: 1,
            skipped: 0,
            freed: 0,
        };
        assert_eq!(run.remaining(), ["b", "c"]);
        run.record(Outcome::Skipped);
        run.record(Outcome::Done { freed: 5 });
        assert!(run.remaining().is_empty());
        assert_eq!((run.done, run.skipped, run.freed), (2, 1, 5));
    }
}
