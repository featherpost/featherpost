//! Backups: the run, the restore check, export and restore, and the parts
//! the rest of the app calls (Settings › Backup, the destinations, the
//! status the admin shows, the run history). This module holds the shared
//! state keys and parts and re-exports the API of its files.

pub mod alerts;
pub mod check;
pub mod connect;
pub mod crypt;
mod destinations;
mod due;
pub mod export;
mod export_zip;
mod history;
pub mod manifest;
pub mod pack;
pub mod restore;
pub mod restore_data;
pub mod restore_fetch;
mod restore_state;
pub mod retention;
pub mod run;
mod run_finish;
mod run_steps;
pub mod schedule;
mod settings;
mod status;
#[cfg(test)]
mod test_support;
mod work;

use std::sync::atomic::{AtomicBool, AtomicU64};

use tokio::sync::Notify;

use crate::config::Config;
use crate::db::Db;
use crate::services::notifications::NotifyParts;
use crate::services::remote::drive_connect::DriveEndpoints;

pub use crate::services::backup_error::{BackupError, ERROR_CODES};
pub use destinations::{Destination, active, open_remote, sync_configured_at, usable};
pub use due::{CHECK_EVERY, check_due, record_scheduled_attempt, scheduled_due};
pub use history::{HISTORY_PER_PAGE, HistoryRun, RUNS_KEEP, history, purge_old_runs, run_row};
pub use run::note_change;
pub use settings::{
    BackupSettings, DEFAULT_EVERY_HOURS, DEFAULT_KEEP, DEFAULT_START, EVERY_HOURS, KEEP,
    SaveOutcome, SettingsInput, save_settings, settings,
};
pub use status::{Status, status};
pub use work::catch_panic;

/// `drive` or `s3`; empty when none was chosen.
pub const DESTINATION_KEY: &str = "backup_destination";
pub const EVERY_HOURS_KEY: &str = "backup_every_hours";
/// `HH:MM`, in the site time zone.
pub const START_KEY: &str = "backup_start";
pub const KEEP_KEY: &str = "backup_keep";
/// When a destination first became usable; removed when none is.
pub const CONFIGURED_AT_KEY: &str = "backup_configured_at";
pub const LAST_SUCCESS_AT_KEY: &str = "backup_last_success_at";
pub const LAST_CHECK_AT_KEY: &str = "backup_last_check_at";
pub const LAST_CHECK_OK_KEY: &str = "backup_last_check_ok";
/// The "no backup place" notice was raised.
pub const UNSET_NOTIFIED_KEY: &str = "backup_unset_notified";
/// When the job last started a scheduled run (the time it looked).
pub const LAST_SCHEDULED_AT_KEY: &str = "backup_last_scheduled_at";

/// The parts of the state the backup services work on.
pub struct BackupParts<'a> {
    pub db: &'a Db,
    pub cfg: &'a Config,
    /// Wakes the backup job (a run now, a settings change).
    pub wake: &'a Notify,
    /// Bytes sent by the run in progress.
    pub progress: &'a AtomicU64,
    /// Set by "Back up now"; the job takes it.
    pub manual: &'a AtomicBool,
    /// Google's endpoints (Drive connect and client).
    pub drive: &'a DriveEndpoints,
    pub notify: NotifyParts<'a>,
}

/// What owns the backup state (the application state).
pub trait BackupSource {
    /// The parts the backup services work on.
    fn backup_parts(&self) -> BackupParts<'_>;
}
