//! The storage monitor: how full the data disk is, its level, and what the
//! blog's own files take (the snapshot shown by the admin and refreshed by
//! `jobs::storage`).
//!
//! - The disk reading is `statvfs` on `DATA_DIR`: `free` is the space
//!   unprivileged users may still write (`f_bavail`), `used = total - free`.
//! - The level uses the exact ratio; the percent shown is floored.
//! - The parts come from a walk of `media/` and `pages/` (symlinks are
//!   never followed) and a few queries: the trash share is moved out of
//!   images and HTML posts.

mod alert;
mod disk;
mod measure;
mod snapshot;

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use crate::db::Db;
use crate::services::senders::Senders;

pub use alert::{
    ALERT_EXTERNAL_KEY, ALERT_HOLD, ALERT_LEVEL_KEY, ALERT_SENT_AT_KEY, AlertDecision,
    check_upload, decide, evaluate_alert,
};
pub use disk::{DiskUsage, Level, MIN_FREE, disk_usage, level, read_disk};
pub(crate) use measure::{database_bytes, dir_size};
pub use measure::{measure, measure_disk};
pub(crate) use snapshot::load;
pub use snapshot::{Orphans, Parts, SNAPSHOT_KEY, Snapshot, cached, store};

/// The parts of the state the storage monitor works on.
pub struct StorageParts<'a> {
    pub db: &'a Db,
    pub data_dir: &'a Path,
    pub media_dir: PathBuf,
    pub pages_dir: PathBuf,
    pub database_path: &'a Path,
    /// The last snapshot, in memory.
    pub snapshot: &'a RwLock<Option<Snapshot>>,
    /// A fixed reading instead of statvfs; tests only.
    pub probe: &'a RwLock<Option<DiskUsage>>,
    /// Held while the disk alert rule runs: one evaluator at a time.
    pub alert_lock: &'a tokio::sync::Mutex<()>,
    /// Wakes the notification sender after an external notice is queued.
    pub wake: &'a tokio::sync::Notify,
    /// Which outside channels are configured (for [`notifications::channels`]).
    pub senders: &'a dyn Senders,
}

/// What owns the storage monitor's state (the application state): the
/// job works on any such owner.
pub trait StorageSource {
    /// The parts the monitor works on.
    fn storage_parts(&self) -> StorageParts<'_>;
}
