//! Storage cleanup tools: each has a preview (the list the admin confirms)
//! and a step that acts on one confirmed item.
//!
//! - **The preview is the contract.** It lists at most [`PREVIEW_MAX`]
//!   items, largest first; the confirm posts the ticked keys. Each item is
//!   checked again just before acting ([`run_one`]): one that no longer
//!   qualifies is skipped and counted.
//! - **One run at a time** app-wide: a `running` row in `cleanup_runs`
//!   (unique index `cleanup_runs_one_running`). Only the tools are locked.
//! - The background runner (`jobs::cleanup`) works through the keys one at
//!   a time, storing the progress after each, then [`finish`]es the run:
//!   one audit entry `storage.<tool>`, a `cleanup.finished` notification.
//! - At start-up a run left `running` becomes `interrupted`
//!   ([`interrupt_running`]); items already done stay done.

use crate::security::permissions::Perm;
use crate::services::access;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Serialize;
use serde_json::json;

use crate::db::Db;
use crate::repo;
use crate::services::library::PostRef;
use crate::services::notifications::{self, Channels, Severity};
use crate::services::storage::StorageSource;
use crate::services::users::User;
use crate::services::{ClearPages, ServiceError};

pub mod largest;
pub mod orphans;
pub mod recompress;
pub mod revisions;
pub mod trash;
pub mod unused;
pub mod vacuum;

/// The most items a preview lists and a confirm may send.
pub const PREVIEW_MAX: usize = 5_000;

/// The most keys listed in a run's audit entry.
pub const AUDIT_MAX: usize = 200;

/// How long a finished run stays on the Storage page.
pub const RECENT: jiff::SignedDuration = jiff::SignedDuration::from_mins(10);

/// A cleanup tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Largest,
    UnusedImages,
    Trash,
    Revisions,
    Recompress,
    Orphans,
    Vacuum,
}

impl Tool {
    /// Every tool, in the Storage page's order.
    pub const ALL: [Tool; 7] = [
        Tool::Largest,
        Tool::UnusedImages,
        Tool::Trash,
        Tool::Revisions,
        Tool::Recompress,
        Tool::Orphans,
        Tool::Vacuum,
    ];

    /// The tools built so far: the Storage page lists only these.
    pub const BUILT: [Tool; 7] = Tool::ALL;

    /// The name in the address (`/admin/storage/<slug>`).
    pub fn slug(self) -> &'static str {
        match self {
            Tool::Largest => "largest",
            Tool::UnusedImages => "unused-images",
            Tool::Trash => "trash",
            Tool::Revisions => "revisions",
            Tool::Recompress => "recompress",
            Tool::Orphans => "orphans",
            Tool::Vacuum => "vacuum",
        }
    }

    /// The stored name (`cleanup_runs.tool`, the audit action
    /// `storage.<code>`, the notification param `tool`).
    pub fn code(self) -> &'static str {
        match self {
            Tool::Largest => "largest",
            Tool::UnusedImages => "unused_images",
            Tool::Trash => "trash",
            Tool::Revisions => "revisions",
            Tool::Recompress => "recompress",
            Tool::Orphans => "orphans",
            Tool::Vacuum => "vacuum",
        }
    }

    /// The tool named `slug` in an address.
    pub fn from_slug(slug: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|t| t.slug() == slug)
    }

    /// The tool stored as `code`.
    pub fn from_code(code: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|t| t.code() == code)
    }

    /// Built and listed on the Storage page.
    pub fn is_built(self) -> bool {
        Tool::BUILT.contains(&self)
    }

    /// Only shows a list: nothing to confirm or run.
    pub fn view_only(self) -> bool {
        self == Tool::Largest
    }

    /// Acts on its untickable items as a whole (Compact the database):
    /// the confirm posts them. Another tool's untickable item is listed
    /// only, and refused at run time if it is posted anyway.
    pub fn acts_on_whole(self) -> bool {
        self == Tool::Vacuum
    }

    /// A run that acted on an item changed what the blog shows: the page
    /// cache is cleared after it.
    pub fn changes_content(self) -> bool {
        !matches!(self, Tool::Largest | Tool::Vacuum)
    }
}

/// One line of a preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    /// What the confirm posts (an ID, a path, `db`).
    pub key: String,
    pub label: String,
    pub bytes: u64,
    /// Ticked when the page opens.
    pub ticked: bool,
    /// Has a tick box (false: listed only, or acted on as a whole).
    pub tickable: bool,
    /// The admin catalog key of a short note (the kind of item, why it is
    /// not tickable).
    pub note: Option<String>,
    /// The `{n}` of the note, when it has one (Old revisions: how many
    /// revisions or versions go).
    pub count: Option<u64>,
    /// The posts using it.
    pub used_by: Vec<PostRef>,
    /// A small image URL.
    pub thumb: Option<String>,
    /// When it happened (RFC 3339): a trashed post's time in the trash.
    pub when: Option<String>,
    /// What recompressing it makes of it (Recompress large originals).
    pub resize: Option<Resize>,
}

/// An image as "Recompress large originals" lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Resize {
    /// Its size as shown, in pixels.
    pub w: u32,
    pub h: u32,
    /// The width it gets; `None` when it keeps its size (only encoded
    /// again).
    pub to_w: Option<u32>,
    /// Its bytes now.
    pub size: u64,
    /// ≈ its bytes after (an estimate); `None` when it cannot be done.
    pub after: Option<u64>,
}

/// What a tool would do now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub tool: Tool,
    /// At most [`PREVIEW_MAX`], largest first.
    pub items: Vec<Item>,
    /// Candidates past [`PREVIEW_MAX`]: offered again after this run.
    pub more: u64,
    /// What the listed items take (or would free).
    pub total_bytes: u64,
    /// The admin catalog key of why the tool cannot run now.
    pub refused: Option<&'static str>,
    /// The current size of what the tool works on, when it has one
    /// (Compact the database: the database).
    pub current_bytes: Option<u64>,
}

impl Preview {
    /// Sort largest first, cap at [`PREVIEW_MAX`] and count the rest.
    pub fn new(tool: Tool, mut items: Vec<Item>) -> Self {
        items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.key.cmp(&b.key)));
        let more = items.len().saturating_sub(PREVIEW_MAX) as u64;
        items.truncate(PREVIEW_MAX);
        let total_bytes = items.iter().map(|i| i.bytes).sum();
        Self {
            tool,
            items,
            more,
            total_bytes,
            refused: None,
            current_bytes: None,
        }
    }
}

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

/// The parts of the state the cleanup tools work on.
pub struct CleanupParts<'a> {
    pub db: &'a Db,
    pub media_dir: PathBuf,
    pub pages_dir: PathBuf,
    pub themes_dir: PathBuf,
    pub database_path: &'a Path,
    /// The public page cache, cleared after a run that changed content.
    pub pages: &'a dyn ClearPages,
    /// Wakes the runner (`jobs::cleanup`) after a run was started.
    pub wake: &'a tokio::sync::Notify,
    /// The memory one image decode may take (`MEDIA_DECODE_BUDGET_MIB`).
    pub decode_budget: crate::services::variants::DecodeBudget,
}

/// What owns the cleanup tools' state (the application state). It is also
/// a [`StorageSource`]: tools read the disk, and the runner refreshes the
/// storage snapshot after a run.
pub trait CleanupSource: StorageSource + Send + Sync {
    /// The parts the tools work on.
    fn cleanup_parts(&self) -> CleanupParts<'_>;
}

/// The preview of `tool`, as `actor`.
pub async fn preview(
    state: &impl CleanupSource,
    actor: &User,
    tool: Tool,
) -> Result<Preview, ServiceError> {
    access::require(actor, Perm::StorageManage)?;
    match tool {
        Tool::Largest => Ok(largest::preview(state).await?),
        Tool::UnusedImages => Ok(unused::preview(state).await?),
        Tool::Trash => Ok(trash::preview(state).await?),
        Tool::Revisions => Ok(revisions::preview(state).await?),
        Tool::Recompress => Ok(recompress::preview(state).await?),
        Tool::Orphans => Ok(orphans::preview(state).await?),
        Tool::Vacuum => Ok(vacuum::preview(state).await?),
    }
}

/// What `tool` would free now, counting every candidate (not only the
/// first [`PREVIEW_MAX`]); 0 for a view-only tool or one not built yet.
pub async fn estimate(state: &impl CleanupSource, tool: Tool) -> anyhow::Result<u64> {
    match tool {
        Tool::UnusedImages => unused::estimate(state).await,
        Tool::Trash => trash::estimate(state).await,
        Tool::Revisions => revisions::estimate(state).await,
        Tool::Recompress => recompress::estimate(state).await,
        Tool::Orphans => orphans::estimate(state).await,
        Tool::Vacuum => vacuum::estimate(state).await,
        _ => Ok(0),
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

/// The conflict code of a confirm while another run is active.
pub const RUNNING_CODE: &str = "cleanup_running";

/// The admin catalog key of a confirm with no item or too many.
pub const ITEMS_INVALID_KEY: &str = "storage.items_invalid";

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
pub async fn current(db: &Db) -> anyhow::Result<Option<RunView>> {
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

/// Why a run failed, when it is one the admin is told in their language.
/// Its [`code`](Failure::code) is what `cleanup_runs.error` and the
/// `error` param of the `cleanup.finished` notification hold; any other
/// failure is stored as plain text ([`failure_text`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// A write found the disk full (Recompress large originals).
    DiskFull,
    /// Compact the database: the disk has less free space than the
    /// database takes.
    VacuumNoRoom,
    /// Compact the database: the database is over [`vacuum::MAX_BYTES`].
    VacuumTooBig,
}

impl Failure {
    pub const ALL: [Failure; 3] = [
        Failure::DiskFull,
        Failure::VacuumNoRoom,
        Failure::VacuumTooBig,
    ];

    /// The stored code.
    pub fn code(self) -> &'static str {
        match self {
            Failure::DiskFull => "disk_full",
            Failure::VacuumNoRoom => "vacuum_no_room",
            Failure::VacuumTooBig => "vacuum_too_big",
        }
    }

    /// The failure stored as `code`.
    pub fn from_code(code: &str) -> Option<Failure> {
        Failure::ALL.into_iter().find(|f| f.code() == code)
    }

    /// The admin catalog key of its reason (`storage.error.<code>`).
    pub fn key(self) -> &'static str {
        match self {
            Failure::DiskFull => "storage.error.disk_full",
            Failure::VacuumNoRoom => "storage.error.vacuum_no_room",
            Failure::VacuumTooBig => "storage.error.vacuum_too_big",
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Failure::DiskFull => "the disk is full",
            Failure::VacuumNoRoom => "not enough free disk to compact the database",
            Failure::VacuumTooBig => "the database is too big to compact",
        })
    }
}

impl std::error::Error for Failure {}

/// What `cleanup_runs.error` stores for `err`: the code of a [`Failure`]
/// anywhere in its chain, or of a write that found the disk full; else
/// the error's text.
pub fn failure_text(err: &anyhow::Error) -> String {
    for cause in err.chain() {
        if let Some(failure) = cause.downcast_ref::<Failure>() {
            return failure.code().to_string();
        }
        if cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::StorageFull)
        {
            return Failure::DiskFull.code().to_string();
        }
    }
    format!("{err:#}")
}

/// The admin catalog key of a stored run error, when it is a known code.
pub fn failure_key(error: &str) -> Option<&'static str> {
    Failure::from_code(error).map(Failure::key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_codes_round_trip() {
        for tool in Tool::ALL {
            assert_eq!(Tool::from_slug(tool.slug()), Some(tool));
            assert_eq!(Tool::from_code(tool.code()), Some(tool));
        }
        assert_eq!(Tool::UnusedImages.slug(), "unused-images");
        assert_eq!(Tool::UnusedImages.code(), "unused_images");
        assert_eq!(Tool::from_slug("nope"), None);
    }

    fn item(key: &str, bytes: u64) -> Item {
        Item {
            key: key.into(),
            label: key.into(),
            bytes,
            ticked: true,
            tickable: true,
            note: None,
            count: None,
            used_by: Vec::new(),
            thumb: None,
            when: None,
            resize: None,
        }
    }

    #[test]
    fn a_preview_is_largest_first_and_capped() {
        let items = (0..PREVIEW_MAX as u64 + 3)
            .map(|i| item(&i.to_string(), i))
            .collect();
        let p = Preview::new(Tool::Trash, items);
        assert_eq!(p.items.len(), PREVIEW_MAX);
        assert_eq!(p.more, 3);
        assert_eq!(p.items[0].bytes, PREVIEW_MAX as u64 + 2);
        assert!(p.items.windows(2).all(|w| w[0].bytes >= w[1].bytes));
    }

    #[test]
    fn failures_are_stored_as_codes() {
        for failure in Failure::ALL {
            assert_eq!(Failure::from_code(failure.code()), Some(failure));
            assert_eq!(failure_key(failure.code()), Some(failure.key()));
            let err = anyhow::Error::new(failure).context("while running");
            assert_eq!(failure_text(&err), failure.code());
        }
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let err = anyhow::Error::new(full).context("cannot write");
        assert_eq!(failure_text(&err), "disk_full");
        let err = anyhow::anyhow!("boom").context("cannot read");
        assert_eq!(failure_text(&err), "cannot read: boom");
        assert_eq!(failure_key("cannot read: boom"), None);
    }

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
