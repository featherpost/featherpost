//! Backups: the parts the rest of the app calls (the change counter, the
//! run history upkeep, Settings › Backup and the status the admin shows).

pub mod alerts;
pub mod check;
pub mod connect;
pub mod crypt;
pub mod export;
pub mod manifest;
pub mod pack;
pub mod restore;
pub mod retention;
pub mod run;
pub mod schedule;

use crate::security::permissions::Perm;
use crate::services::access;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use jiff::Timestamp;
use jiff::civil::Time;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::config::{Config, DeployMode};
use crate::db::Db;
use crate::repo;
use crate::repo::backups::RunRow;
use crate::services::ServiceError;
use crate::services::notifications::NotifyParts;
use crate::services::remote::Remote;
use crate::services::remote::drive::{DriveEndpoints, DriveToken};
use crate::services::users::User;

/// Why a backup step failed. [`BackupError::code`] is the stable word stored
/// in the run history and shown in the admin; `Display` never holds a secret.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("the disk is full")]
    DiskFull,
    #[error("wrong or missing passphrase")]
    Passphrase,
    #[error("network error")]
    Network,
    #[error("Google Drive refused the saved login")]
    DriveUnauthorized,
    #[error("Google Drive is out of space")]
    DriveQuota,
    #[error("the S3 store denied access")]
    S3Denied,
    #[error("not found in the S3 store")]
    S3NotFound,
    #[error("a pack the backup needs is missing")]
    PackMissing,
    #[error("no backup place is set up")]
    NotConfigured,
    #[error("another backup is running")]
    Busy,
    /// An export whose download was stopped or stalled.
    #[error("the download was cancelled")]
    Cancelled,
    /// The remote said no; the text has been through `redact`.
    #[error("remote error: {0}")]
    Remote(String),
    #[error("file error: {0}")]
    Io(String),
    /// `PRAGMA integrity_check` (or a hash) did not pass.
    #[error("integrity check failed: {0}")]
    Integrity(String),
    /// The acting user may not do this; shown as the admin 404 page.
    #[error("not found")]
    NotFound,
}

impl BackupError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::DiskFull => "disk_full",
            Self::Passphrase => "passphrase",
            Self::Network => "network",
            Self::DriveUnauthorized => "drive_unauthorized",
            Self::DriveQuota => "drive_quota",
            Self::S3Denied => "s3_denied",
            Self::S3NotFound => "s3_not_found",
            Self::PackMissing => "pack_missing",
            Self::NotConfigured => "not_configured",
            Self::Busy => "busy",
            Self::Cancelled => "cancelled",
            Self::Remote(_) => "remote",
            Self::Io(_) => "io",
            Self::Integrity(_) => "integrity",
            Self::NotFound => "not_found",
        }
    }

    /// A `remote` error with every secret removed from `text`.
    pub fn remote(text: &str, secrets: &[&str]) -> Self {
        Self::Remote(crate::services::senders::redact(text, secrets))
    }
}

/// Every code [`BackupError::code`] returns; each has a
/// `backup.error.<code>` catalog text.
pub const ERROR_CODES: [&str; 15] = [
    "disk_full",
    "passphrase",
    "network",
    "drive_unauthorized",
    "drive_quota",
    "s3_denied",
    "s3_not_found",
    "pack_missing",
    "not_configured",
    "busy",
    "cancelled",
    "remote",
    "io",
    "integrity",
    "not_found",
];

impl From<std::io::Error> for BackupError {
    fn from(err: std::io::Error) -> Self {
        if err.kind() == std::io::ErrorKind::StorageFull {
            Self::DiskFull
        } else {
            // The OS message only: `io::Error` text never holds a path or
            // a passphrase.
            Self::Io(err.to_string())
        }
    }
}

/// Run `fut`; `None` when it panicked (the backup job runs each look
/// through it, so a panic does not end the job).
pub async fn catch_panic<'a, T>(
    fut: impl std::future::Future<Output = T> + Send + 'a,
) -> Option<T> {
    run::CatchUnwind(Box::pin(fut)).await.ok()
}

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
/// Time between restore checks.
pub const CHECK_EVERY: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 7);

/// The choices of "Tần suất" (hours between runs).
pub const EVERY_HOURS: [u8; 4] = [1, 6, 12, 24];
/// The choices of "Giữ lại" (backups kept).
pub const KEEP: [u16; 5] = [7, 14, 30, 60, 90];
pub const DEFAULT_EVERY_HOURS: u8 = 6;
pub const DEFAULT_START: Time = jiff::civil::time(3, 0, 0, 0);
pub const DEFAULT_KEEP: u16 = 14;

/// Where backups go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Drive,
    S3,
}

impl Destination {
    pub fn code(self) -> &'static str {
        match self {
            Self::Drive => "drive",
            Self::S3 => "s3",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "drive" => Some(Self::Drive),
            "s3" => Some(Self::S3),
            _ => None,
        }
    }
}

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

/// Settings › Backup as stored, with defaults for anything missing or
/// unusable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupSettings {
    /// The chosen destination; `None` means the default (see [`active`]).
    pub destination: Option<Destination>,
    pub every_hours: u8,
    pub start: Time,
    pub keep: u16,
}

/// Values submitted by the Settings › Backup form.
pub struct SettingsInput<'a> {
    pub destination: &'a str,
    pub every_hours: &'a str,
    pub start: &'a str,
    pub keep: &'a str,
}

/// What saving changed for the next run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveOutcome {
    /// Backups the next successful run will delete (a lower "Giữ lại").
    pub will_remove: u32,
}

/// What the admin shows about backups (Settings › Backup, the Storage
/// card, the history summary, the dashboard tile).
#[derive(Debug)]
pub struct Status {
    /// The destination in use ([`active`]).
    pub destination: Option<Destination>,
    /// The Google account Drive is connected to.
    pub connected_email: Option<String>,
    pub encrypted: bool,
    pub every_hours: u8,
    pub start: Time,
    pub keep: u16,
    pub last_success_at: Option<Timestamp>,
    /// Bytes the last successful run sent.
    pub last_success_bytes: i64,
    /// `None` while no destination is usable.
    pub next_run_at: Option<Timestamp>,
    /// When the last restore check ran (stored timestamp) and whether it
    /// passed.
    pub last_check: Option<(String, bool)>,
    /// The newest finished backup run, when it failed.
    pub last_failed: Option<RunRow>,
    /// The run in progress and the bytes it has sent.
    pub running: Option<(RunRow, u64)>,
    /// Bytes this blog holds at the destination.
    pub remote_bytes: i64,
    /// Backups (manifests) kept at the destination.
    pub backups_kept: i64,
    pub s3_configured: bool,
    pub google_configured: bool,
    /// Whether Google can redirect back here: always in a public mode;
    /// locally only when the admin is opened on a loopback host.
    pub drive_redirect_ok: bool,
}

/// `HH:MM`, two digits each.
fn parse_start(text: &str) -> Option<Time> {
    let (hour, minute) = text.split_once(':')?;
    let two_digits = |p: &str| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit());
    if !two_digits(hour) || !two_digits(minute) {
        return None;
    }
    Time::new(hour.parse().ok()?, minute.parse().ok()?, 0, 0).ok()
}

fn parse_every(text: &str) -> Option<u8> {
    text.parse().ok().filter(|v| EVERY_HOURS.contains(v))
}

fn parse_keep(text: &str) -> Option<u16> {
    text.parse().ok().filter(|v| KEEP.contains(v))
}

fn format_start(start: Time) -> String {
    start.strftime("%H:%M").to_string()
}

/// The stored backup settings.
pub async fn settings(db: &Db) -> anyhow::Result<BackupSettings> {
    let found: std::collections::HashMap<String, Value> = repo::settings::get_many(
        &db.read,
        &[DESTINATION_KEY, EVERY_HOURS_KEY, START_KEY, KEEP_KEY],
    )
    .await?;
    let text = |key: &str| found.get(key).and_then(Value::as_str);
    let number = |key: &str| {
        found
            .get(key)
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
    };
    Ok(BackupSettings {
        destination: text(DESTINATION_KEY).and_then(Destination::from_code),
        every_hours: number(EVERY_HOURS_KEY)
            .as_deref()
            .and_then(parse_every)
            .unwrap_or(DEFAULT_EVERY_HOURS),
        start: text(START_KEY)
            .and_then(parse_start)
            .unwrap_or(DEFAULT_START),
        keep: number(KEEP_KEY)
            .as_deref()
            .and_then(parse_keep)
            .unwrap_or(DEFAULT_KEEP),
    })
}

/// The saved Drive connection; an unreadable `drive.json` counts as none
/// (logged).
fn drive_token(cfg: &Config) -> Option<DriveToken> {
    crate::services::remote::drive::load_token(&cfg.secrets_dir()).unwrap_or_else(|err| {
        tracing::warn!(err = %format!("{err:#}"), "cannot read the Drive connection");
        None
    })
}

fn usable_with(cfg: &Config, drive_connected: bool) -> Vec<Destination> {
    let mut found = Vec::new();
    if cfg.google.is_some() && drive_connected {
        found.push(Destination::Drive);
    }
    if cfg.backup.s3.is_some() {
        found.push(Destination::S3);
    }
    found
}

/// The chosen destination if usable, else the first usable one.
fn pick(chosen: Option<Destination>, usable: &[Destination]) -> Option<Destination> {
    chosen
        .filter(|d| usable.contains(d))
        .or_else(|| usable.first().copied())
}

/// The destinations that can be used now, Drive first: Drive needs the
/// Google client and a saved connection (`drive.json`), S3 its config.
pub fn usable(parts: &BackupParts<'_>) -> Vec<Destination> {
    usable_with(parts.cfg, drive_token(parts.cfg).is_some())
}

/// The chosen destination if usable, else Drive if usable, else S3.
pub async fn active(parts: &BackupParts<'_>) -> anyhow::Result<Option<Destination>> {
    let chosen = settings(parts.db).await?.destination;
    Ok(pick(chosen, &usable(parts)))
}

/// A client for `d`; fails when `d` is not usable.
pub fn open_remote(parts: &BackupParts<'_>, d: Destination) -> anyhow::Result<Box<dyn Remote>> {
    match d {
        Destination::Drive => {
            let client = parts.cfg.google.clone().ok_or(BackupError::NotConfigured)?;
            let token = crate::services::remote::drive::load_token(&parts.cfg.secrets_dir())?
                .ok_or(BackupError::NotConfigured)?;
            Ok(Box::new(crate::services::remote::drive::Drive::new(
                parts.drive.clone(),
                client,
                token,
            )))
        }
        Destination::S3 => {
            let cfg = parts
                .cfg
                .backup
                .s3
                .as_ref()
                .ok_or(BackupError::NotConfigured)?;
            Ok(Box::new(crate::services::remote::s3::S3::new(cfg)))
        }
    }
}

/// Keep [`CONFIGURED_AT_KEY`] in step: set to `now` when a destination is
/// usable and it is not set yet, removed when none is usable.
pub async fn sync_configured_at(parts: &BackupParts<'_>, now: Timestamp) -> anyhow::Result<()> {
    sync_configured(parts.db, !usable(parts).is_empty(), now).await
}

async fn sync_configured(db: &Db, any_usable: bool, now: Timestamp) -> anyhow::Result<()> {
    let set = repo::settings::get_raw(&db.read, CONFIGURED_AT_KEY)
        .await?
        .is_some();
    if any_usable && !set {
        repo::settings::set(&db.write, CONFIGURED_AT_KEY, &crate::db::timestamp(now)).await?;
    } else if !any_usable && set {
        repo::settings::delete(&db.write, CONFIGURED_AT_KEY).await?;
    }
    Ok(())
}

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

/// Validate and store Settings › Backup, wake the job, and say how many
/// backups the next success will remove. Audited as `settings.backup` with
/// the changed field names.
pub async fn save_settings(
    parts: &BackupParts<'_>,
    actor: &User,
    input: &SettingsInput<'_>,
) -> Result<SaveOutcome, ServiceError> {
    access::require(actor, Perm::BackupManage)?;
    let usable = usable(parts);
    let destination = match input.destination.trim() {
        "" => None,
        code => Some(
            Destination::from_code(code)
                .filter(|d| usable.contains(d))
                .ok_or(ServiceError::InvalidInput("error.backup_destination"))?,
        ),
    };
    let every_hours = parse_every(input.every_hours.trim())
        .ok_or(ServiceError::InvalidInput("error.backup_every"))?;
    let start =
        parse_start(input.start.trim()).ok_or(ServiceError::InvalidInput("error.backup_start"))?;
    let keep =
        parse_keep(input.keep.trim()).ok_or(ServiceError::InvalidInput("error.backup_keep"))?;
    let new = BackupSettings {
        destination,
        every_hours,
        start,
        keep,
    };
    let old = settings(parts.db).await?;
    let changed: Vec<&str> = [
        ("destination", old.destination != new.destination),
        ("every_hours", old.every_hours != new.every_hours),
        ("start", old.start != new.start),
        ("keep", old.keep != new.keep),
    ]
    .into_iter()
    .filter_map(|(name, differs)| differs.then_some(name))
    .collect();
    let destination_code = new.destination.map_or("", Destination::code);
    let start_text = format_start(new.start);

    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::settings::set(&mut *tx, DESTINATION_KEY, destination_code).await?;
    repo::settings::set(&mut *tx, EVERY_HOURS_KEY, &new.every_hours).await?;
    repo::settings::set(&mut *tx, START_KEY, &start_text).await?;
    repo::settings::set(&mut *tx, KEEP_KEY, &new.keep).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "settings.backup",
        Some("settings:backup"),
        &json!({
            "changed": changed,
            "destination": destination_code,
            "every_hours": new.every_hours,
            "start": start_text,
            "keep": new.keep,
        }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;

    sync_configured(parts.db, !usable.is_empty(), Timestamp::now()).await?;
    // The job recomputes its next slot.
    parts.wake.notify_one();
    let will_remove = match pick(new.destination, &usable) {
        Some(d) => {
            let kept = repo::backups::count_objects(&parts.db.read, d.code(), "manifest").await?;
            u32::try_from((kept - i64::from(new.keep)).max(0)).unwrap_or(u32::MAX)
        }
        None => 0,
    };
    Ok(SaveOutcome { will_remove })
}

/// `localhost`, `127.0.0.1` or `[::1]`, with or without a port.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let (name, port) = match host.strip_prefix("[::1]") {
        Some(rest) => ("[::1]", rest),
        None => host.split_once(":").unwrap_or((host, "")),
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .unwrap_or(port)
            .bytes()
            .all(|b| b.is_ascii_digit());
    port_ok && (name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "[::1]")
}

/// The backup status at `now`. `host` is the request's `Host`, for
/// [`Status::drive_redirect_ok`] in local mode.
pub async fn status(
    parts: &BackupParts<'_>,
    now: Timestamp,
    host: Option<&str>,
) -> anyhow::Result<Status> {
    let token = drive_token(parts.cfg);
    let usable = usable_with(parts.cfg, token.is_some());
    sync_configured(parts.db, !usable.is_empty(), now).await?;
    let chosen = settings(parts.db).await?;
    let destination = pick(chosen.destination, &usable);
    let read = &parts.db.read;

    let next_run_at = match destination {
        Some(_) => {
            let site = crate::services::settings::site(parts.db).await?;
            Some(schedule::next_slot(
                now,
                &site.timezone,
                chosen.every_hours,
                chosen.start,
            ))
        }
        None => None,
    };
    let (last_success_at, last_success_bytes) = match repo::backups::last_success(read).await? {
        Some(run) => (
            run.finished_at.as_deref().and_then(|t| t.parse().ok()),
            run.bytes_sent,
        ),
        // Runs are purged after 90 days; the setting stays.
        None => {
            let at: Option<String> = repo::settings::get(read, LAST_SUCCESS_AT_KEY).await?;
            (at.and_then(|t| t.parse().ok()), 0)
        }
    };
    let check_at: Option<String> = repo::settings::get(read, LAST_CHECK_AT_KEY).await?;
    let check_ok: Option<bool> = repo::settings::get(read, LAST_CHECK_OK_KEY).await?;
    let last_failed = repo::backups::last_finished_backup(read)
        .await?
        .filter(|run| run.status == "failed");
    let running = repo::backups::running_run(read)
        .await?
        .map(|run| (run, parts.progress.load(Ordering::Relaxed)));
    let (remote_bytes, backups_kept) = match destination {
        Some(d) => (
            repo::backups::remote_bytes(read, d.code()).await?,
            repo::backups::count_objects(read, d.code(), "manifest").await?,
        ),
        None => (0, 0),
    };
    Ok(Status {
        destination,
        connected_email: token.map(|t| t.email),
        encrypted: parts.cfg.backup.passphrase.is_some(),
        every_hours: chosen.every_hours,
        start: chosen.start,
        keep: chosen.keep,
        last_success_at,
        last_success_bytes,
        next_run_at,
        last_check: check_at.map(|at| (at, check_ok.unwrap_or(false))),
        last_failed,
        running,
        remote_bytes,
        backups_kept,
        s3_configured: parts.cfg.backup.s3.is_some(),
        google_configured: parts.cfg.google.is_some(),
        drive_redirect_ok: parts.cfg.mode != DeployMode::Local
            || host.is_some_and(is_loopback_host),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppState;
    use crate::config::Secret;

    const S3_VARS: &[(&str, &str)] = &[
        ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
        ("BACKUP_S3_BUCKET", "b"),
        ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
        ("BACKUP_S3_SECRET_KEY", "secret-key"),
    ];
    pub(super) const GOOGLE_VARS: &[(&str, &str)] = &[
        ("GOOGLE_CLIENT_ID", "id.apps.googleusercontent.com"),
        ("GOOGLE_CLIENT_SECRET", "client-secret"),
    ];

    pub(super) async fn app_state(vars: &[(&str, &str)]) -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_string_lossy().into_owned();
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let cfg = Config::from_lookup(|key| {
            if key == "DATA_DIR" {
                return Some(data.clone());
            }
            vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        })
        .unwrap();
        let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        (dir, AppState::start(cfg, db).await.unwrap())
    }

    pub(super) async fn user(state: &AppState) -> User {
        let id = repo::users::insert(&state.db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        repo::users::find_by_id(&state.db.read, id)
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) fn connect_drive(state: &AppState) {
        let token = DriveToken {
            refresh_token: Secret::new("refresh"),
            email: "owner@gmail.com".into(),
            folder_id: "folder".into(),
            connected_at: "2026-12-12T00:00:00Z".into(),
        };
        crate::services::remote::drive::save_token(&state.cfg.secrets_dir(), &token).unwrap();
    }

    fn input<'a>(
        destination: &'a str,
        every: &'a str,
        start: &'a str,
        keep: &'a str,
    ) -> SettingsInput<'a> {
        SettingsInput {
            destination,
            every_hours: every,
            start,
            keep,
        }
    }

    async fn configured_at(state: &AppState) -> Option<String> {
        repo::settings::get(&state.db.read, CONFIGURED_AT_KEY)
            .await
            .unwrap()
    }

    #[test]
    fn every_error_code_is_listed() {
        let all = [
            BackupError::DiskFull,
            BackupError::Passphrase,
            BackupError::Network,
            BackupError::DriveUnauthorized,
            BackupError::DriveQuota,
            BackupError::S3Denied,
            BackupError::S3NotFound,
            BackupError::PackMissing,
            BackupError::NotConfigured,
            BackupError::Busy,
            BackupError::Cancelled,
            BackupError::Remote(String::new()),
            BackupError::Io(String::new()),
            BackupError::Integrity(String::new()),
            BackupError::NotFound,
        ];
        let codes: Vec<&str> = all.iter().map(BackupError::code).collect();
        assert_eq!(codes, ERROR_CODES);
    }

    #[tokio::test]
    async fn defaults_6h_0300_keep14() {
        let (_dir, state) = app_state(&[]).await;
        let got = settings(&state.db).await.unwrap();
        assert_eq!(
            got,
            BackupSettings {
                destination: None,
                every_hours: 6,
                start: jiff::civil::time(3, 0, 0, 0),
                keep: 14,
            }
        );
        // Unusable stored values fall back to the defaults too.
        repo::settings::set(&state.db.write, EVERY_HOURS_KEY, &5)
            .await
            .unwrap();
        repo::settings::set(&state.db.write, START_KEY, "25:00")
            .await
            .unwrap();
        repo::settings::set(&state.db.write, DESTINATION_KEY, "ftp")
            .await
            .unwrap();
        assert_eq!(settings(&state.db).await.unwrap(), got);
    }

    #[tokio::test]
    async fn save_rejects_bad_values() {
        let (_dir, state) = app_state(S3_VARS).await;
        let actor = user(&state).await;
        let parts = state.backup_parts();
        for (bad, key) in [
            (input("ftp", "6", "03:00", "14"), "error.backup_destination"),
            // Drive is not usable: no Google client.
            (
                input("drive", "6", "03:00", "14"),
                "error.backup_destination",
            ),
            (input("s3", "5", "03:00", "14"), "error.backup_every"),
            (input("s3", "", "03:00", "14"), "error.backup_every"),
            (input("s3", "6", "3:00", "14"), "error.backup_start"),
            (input("s3", "6", "24:00", "14"), "error.backup_start"),
            (input("s3", "6", "ab:cd", "14"), "error.backup_start"),
            (input("s3", "6", "03:60", "14"), "error.backup_start"),
            (input("s3", "6", "03:00", "10"), "error.backup_keep"),
            (input("s3", "6", "03:00", "x"), "error.backup_keep"),
        ] {
            match save_settings(&parts, &actor, &bad).await {
                Err(ServiceError::InvalidInput(got)) => assert_eq!(got, key),
                other => panic!("expected {key}, got {other:?}"),
            }
        }
        // Nothing was stored.
        assert_eq!(
            settings(&state.db).await.unwrap(),
            BackupSettings {
                destination: None,
                every_hours: 6,
                start: DEFAULT_START,
                keep: 14,
            }
        );
        // Good values are stored.
        save_settings(&parts, &actor, &input("s3", "12", "21:30", "30"))
            .await
            .unwrap();
        assert_eq!(
            settings(&state.db).await.unwrap(),
            BackupSettings {
                destination: Some(Destination::S3),
                every_hours: 12,
                start: jiff::civil::time(21, 30, 0, 0),
                keep: 30,
            }
        );
    }

    #[tokio::test]
    async fn save_audits_changed_fields() {
        let (_dir, state) = app_state(S3_VARS).await;
        let actor = user(&state).await;
        let parts = state.backup_parts();
        save_settings(&parts, &actor, &input("", "6", "03:00", "30"))
            .await
            .unwrap();
        save_settings(&parts, &actor, &input("s3", "24", "04:15", "30"))
            .await
            .unwrap();
        let rows: Vec<(Option<i64>, String, String)> = sqlx::query_as(
            "SELECT user_id, target, detail FROM audit_log WHERE action = 'settings.backup' \
             ORDER BY id",
        )
        .fetch_all(&state.db.read)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, Some(actor.id));
        assert_eq!(rows[0].1, "settings:backup");
        let first: Value = serde_json::from_str(&rows[0].2).unwrap();
        assert_eq!(first["changed"], json!(["keep"]));
        assert_eq!(first["keep"], json!(30));
        let second: Value = serde_json::from_str(&rows[1].2).unwrap();
        assert_eq!(
            second["changed"],
            json!(["destination", "every_hours", "start"])
        );
        assert_eq!(second["destination"], json!("s3"));
        assert_eq!(second["start"], json!("04:15"));
    }

    #[tokio::test]
    async fn lowering_keep_reports_will_remove() {
        let (_dir, state) = app_state(S3_VARS).await;
        let actor = user(&state).await;
        let mut conn = state.db.write.acquire().await.unwrap();
        for i in 0..20 {
            repo::backups::insert_object(
                &mut conn,
                &repo::backups::NewObject {
                    destination: "s3".into(),
                    chain: "c".into(),
                    kind: "manifest".into(),
                    name: format!("m{i}"),
                    remote_id: None,
                    stamp: format!("{i:02}"),
                    size: 1,
                    sha256: "00".into(),
                    unreadable: false,
                },
            )
            .await
            .unwrap();
        }
        drop(conn);
        let parts = state.backup_parts();
        let out = save_settings(&parts, &actor, &input("s3", "6", "03:00", "7"))
            .await
            .unwrap();
        assert_eq!(out.will_remove, 13);
        let out = save_settings(&parts, &actor, &input("s3", "6", "03:00", "30"))
            .await
            .unwrap();
        assert_eq!(out.will_remove, 0);
    }

    #[tokio::test]
    async fn active_prefers_chosen_then_drive() {
        let vars: Vec<_> = S3_VARS.iter().chain(GOOGLE_VARS).copied().collect();
        let (_dir, state) = app_state(&vars).await;
        let parts = state.backup_parts();
        // Google client set but not connected: S3 only.
        assert_eq!(usable(&parts), vec![Destination::S3]);
        assert_eq!(active(&parts).await.unwrap(), Some(Destination::S3));
        connect_drive(&state);
        assert_eq!(usable(&parts), vec![Destination::Drive, Destination::S3]);
        // None chosen: Drive.
        assert_eq!(active(&parts).await.unwrap(), Some(Destination::Drive));
        // The chosen one wins.
        repo::settings::set(&state.db.write, DESTINATION_KEY, "s3")
            .await
            .unwrap();
        assert_eq!(active(&parts).await.unwrap(), Some(Destination::S3));
        assert_eq!(open_remote(&parts, Destination::S3).unwrap().kind(), "s3");
        assert_eq!(
            open_remote(&parts, Destination::Drive).unwrap().kind(),
            "drive"
        );
        // Drive chosen but disconnected: S3.
        repo::settings::set(&state.db.write, DESTINATION_KEY, "drive")
            .await
            .unwrap();
        crate::services::remote::drive::delete_token(&state.cfg.secrets_dir()).unwrap();
        assert_eq!(active(&parts).await.unwrap(), Some(Destination::S3));
        assert!(open_remote(&parts, Destination::Drive).is_err());

        let (_dir, bare) = app_state(&[]).await;
        let parts = bare.backup_parts();
        assert!(usable(&parts).is_empty());
        assert_eq!(active(&parts).await.unwrap(), None);
        assert!(open_remote(&parts, Destination::S3).is_err());
    }

    #[tokio::test]
    async fn configured_at_set_when_first_usable() {
        // S3 from the environment: set at start.
        let (_dir, s3) = app_state(S3_VARS).await;
        assert!(configured_at(&s3).await.is_some());

        let (_dir, state) = app_state(GOOGLE_VARS).await;
        let parts = state.backup_parts();
        assert_eq!(configured_at(&state).await, None);
        let t1: Timestamp = "2026-12-12T01:00:00Z".parse().unwrap();
        let t2: Timestamp = "2026-12-12T02:00:00Z".parse().unwrap();
        sync_configured_at(&parts, t1).await.unwrap();
        assert_eq!(configured_at(&state).await, None);
        connect_drive(&state);
        sync_configured_at(&parts, t1).await.unwrap();
        let first = configured_at(&state).await;
        assert_eq!(first.as_deref(), Some("2026-12-12T01:00:00.000Z"));
        // Written once.
        status(&parts, t2, None).await.unwrap();
        assert_eq!(configured_at(&state).await, first);
        // Cleared when nothing is usable.
        crate::services::remote::drive::delete_token(&state.cfg.secrets_dir()).unwrap();
        status(&parts, t2, None).await.unwrap();
        assert_eq!(configured_at(&state).await, None);
    }

    #[tokio::test]
    async fn status_reports_schedule_runs_and_redirect() {
        let (_dir, state) = app_state(S3_VARS).await;
        let parts = state.backup_parts();
        let now: Timestamp = "2026-12-12T10:00:00Z".parse().unwrap();
        let s = status(&parts, now, Some("localhost:3000")).await.unwrap();
        assert_eq!(s.destination, Some(Destination::S3));
        assert!(s.s3_configured && !s.google_configured && !s.encrypted);
        assert_eq!(s.next_run_at, Some("2026-12-12T15:00:00Z".parse().unwrap()));
        assert!(s.last_success_at.is_none() && s.last_failed.is_none());
        assert!(s.running.is_none() && s.last_check.is_none());
        assert!(s.drive_redirect_ok);
        for host in ["127.0.0.1", "[::1]:8080", "LOCALHOST"] {
            assert!(
                status(&parts, now, Some(host))
                    .await
                    .unwrap()
                    .drive_redirect_ok,
                "{host}"
            );
        }
        for host in [
            Some("blog.example.com"),
            Some("localhost.evil.com"),
            Some("[::1]evil"),
            None,
        ] {
            assert!(
                !status(&parts, now, host).await.unwrap().drive_redirect_ok,
                "{host:?}"
            );
        }

        let ok = repo::backups::insert_run(&state.db.write, "scheduled", "s3", None)
            .await
            .unwrap()
            .unwrap();
        let counts = repo::backups::RunCounts {
            bytes_sent: 1234,
            ..Default::default()
        };
        repo::backups::finish_run(&state.db.write, ok, "success", &counts, Some("st"), None)
            .await
            .unwrap();
        let failed = repo::backups::insert_run(&state.db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        repo::backups::finish_run(
            &state.db.write,
            failed,
            "failed",
            &Default::default(),
            None,
            Some("network"),
        )
        .await
        .unwrap();
        repo::backups::insert_run(&state.db.write, "scheduled", "s3", None)
            .await
            .unwrap();
        state.backup_progress.store(42, Ordering::Relaxed);
        repo::settings::set(
            &state.db.write,
            LAST_CHECK_AT_KEY,
            "2026-12-11T03:05:00.000Z",
        )
        .await
        .unwrap();
        repo::settings::set(&state.db.write, LAST_CHECK_OK_KEY, &true)
            .await
            .unwrap();
        let s = status(&parts, now, None).await.unwrap();
        assert!(s.last_success_at.is_some());
        assert_eq!(s.last_success_bytes, 1234);
        assert_eq!(s.last_failed.unwrap().id, failed);
        assert_eq!(s.running.map(|(_, sent)| sent), Some(42));
        assert_eq!(
            s.last_check,
            Some(("2026-12-11T03:05:00.000Z".to_string(), true))
        );

        // Nothing usable: no next run.
        let (_dir, bare) = app_state(&[
            ("DEPLOY_MODE", "single"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("SESSION_SECRET", "0123456789abcdef0123456789abcdef"),
        ])
        .await;
        let s = status(&bare.backup_parts(), now, None).await.unwrap();
        assert_eq!(s.destination, None);
        assert_eq!(s.next_run_at, None);
        assert!(s.drive_redirect_ok);
    }
}
