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

mod failure;
pub mod largest;
pub mod orphans;
mod orphans_walk;
mod preview;
pub mod recompress;
mod recompress_run;
pub mod revisions;
mod run;
mod tool;
pub mod trash;
pub mod unused;
pub mod vacuum;

use std::path::{Path, PathBuf};

use crate::db::Db;
use crate::services::ClearPages;
use crate::services::storage::StorageSource;

pub use failure::{Failure, failure_key, failure_text};
pub use preview::{Item, Preview, Resize, estimate, preview};
pub use run::{
    Claimed, Outcome, RunView, claim, close_failed, current, finish, interrupt_running, run_one,
    save_progress, start,
};
pub use tool::Tool;

/// The most items a preview lists and a confirm may send.
pub const PREVIEW_MAX: usize = 5_000;

/// The most keys listed in a run's audit entry.
pub const AUDIT_MAX: usize = 200;

/// How long a finished run stays on the Storage page.
pub const RECENT: jiff::SignedDuration = jiff::SignedDuration::from_mins(10);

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

/// The conflict code of a confirm while another run is active.
pub const RUNNING_CODE: &str = "cleanup_running";

/// The admin catalog key of a confirm with no item or too many.
pub const ITEMS_INVALID_KEY: &str = "storage.items_invalid";
