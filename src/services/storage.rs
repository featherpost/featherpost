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

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::Context;

use crate::db::Db;
use crate::repo;
use crate::services::ServiceError;
use crate::services::media::files_of;
use crate::services::notifications::{self, Channels, Severity};
use crate::services::senders::Senders;

/// The setting holding the last snapshot (JSON).
pub const SNAPSHOT_KEY: &str = "storage_snapshot";

/// Below this many free bytes the disk is [`Level::Blocked`] whatever its
/// percent (500 MB, decimal).
pub const MIN_FREE: u64 = 500_000_000;

/// One reading of the data disk, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiskUsage {
    pub total: u64,
    /// Available to unprivileged users (`f_bavail`).
    pub free: u64,
    /// `total - free`.
    pub used: u64,
}

impl DiskUsage {
    /// A reading of `total` bytes with `free` available.
    pub fn new(total: u64, free: u64) -> Self {
        Self {
            total,
            free,
            used: total.saturating_sub(free),
        }
    }

    /// Used share of the disk, floored to a whole percent (0 for an empty
    /// total).
    pub fn percent(&self) -> u8 {
        if self.total == 0 {
            return 0;
        }
        let p = u128::from(self.used) * 100 / u128::from(self.total);
        u8::try_from(p.min(100)).unwrap_or(100)
    }

    /// `used / total >= percent / 100`, exactly.
    fn at_least(&self, percent: u128) -> bool {
        u128::from(self.used) * 100 >= u128::from(self.total) * percent
    }
}

/// How full the disk is, lowest first.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Below 80 %.
    Ok,
    /// From 80 %.
    Warning,
    /// From 90 %.
    Critical,
    /// From 95 %, or less than [`MIN_FREE`] bytes free: uploads are refused.
    Blocked,
}

impl Level {
    /// The stored form (settings, notification params).
    pub fn code(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Critical => "critical",
            Self::Blocked => "blocked",
        }
    }

    /// The level of a stored code.
    pub fn from_code(code: &str) -> Option<Level> {
        match code {
            "ok" => Some(Self::Ok),
            "warning" => Some(Self::Warning),
            "critical" => Some(Self::Critical),
            "blocked" => Some(Self::Blocked),
            _ => None,
        }
    }
}

/// The level of a reading, from the exact used ratio and the free bytes.
/// A reading with no total (nothing known) is [`Level::Ok`].
pub fn level(usage: &DiskUsage) -> Level {
    if usage.total == 0 {
        Level::Ok
    } else if usage.free < MIN_FREE || usage.at_least(95) {
        Level::Blocked
    } else if usage.at_least(90) {
        Level::Critical
    } else if usage.at_least(80) {
        Level::Warning
    } else {
        Level::Ok
    }
}

/// Read the disk holding `path`.
pub fn disk_usage(path: &Path) -> std::io::Result<DiskUsage> {
    let st = rustix::fs::statvfs(path)?;
    let total = st.f_blocks.saturating_mul(st.f_frsize);
    let free = st.f_bavail.saturating_mul(st.f_frsize);
    Ok(DiskUsage::new(total, free))
}

/// What the blog's files take, in bytes. No byte counts in two parts, so
/// together they make up the disk used.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Parts {
    /// `media/`, minus the trash share.
    pub images: u64,
    /// `pages/`, minus the trash share and the old versions' share.
    pub html: u64,
    /// The page files of trashed HTML posts and the images only trashed
    /// posts use.
    pub trash: u64,
    /// What the old-revisions cleanup would delete (an estimate): the old
    /// revisions' text (out of `database`) and the old HTML versions (out
    /// of `html`).
    pub revisions: u64,
    /// The database file with its `-wal` and `-shm`, minus the old
    /// revisions' text (floored at 0).
    pub database: u64,
    /// Disk used minus all of the above, floored at 0.
    pub other: u64,
}

/// One measurement.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub disk: DiskUsage,
    pub level: Level,
    /// `None` when only the disk was read (the walk is skipped).
    pub parts: Option<Parts>,
    /// The orphan files found by the same measurement (the estimate of
    /// the cleanup tool "Orphan files"); `None` when not walked, or in a
    /// snapshot stored before they were counted.
    #[serde(default)]
    pub orphans: Option<Orphans>,
    /// RFC 3339 UTC.
    pub measured_at: String,
}

/// The orphan files of a measurement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Orphans {
    pub count: u64,
    pub bytes: u64,
}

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

/// Read the data disk (the probe when one is set).
pub fn read_disk(parts: &StorageParts) -> std::io::Result<DiskUsage> {
    let probe = *parts.probe.read().unwrap_or_else(|p| p.into_inner());
    match probe {
        Some(usage) => Ok(usage),
        None => disk_usage(parts.data_dir),
    }
}

/// Read the disk and work out the parts, and count the orphan files: the
/// folders are walked on a blocking thread.
pub async fn measure(parts: &StorageParts<'_>) -> anyhow::Result<Snapshot> {
    let trashed_html = repo::html_pages::trashed_post_ids(&parts.db.read).await?;
    let trashed_media = repo::media::trashed_only_paths(&parts.db.read).await?;
    let revisions = crate::services::cleanup::revisions::bytes(parts.db).await?;

    let disk = read_disk(parts).context("cannot read the data disk")?;
    let media_dir = parts.media_dir.clone();
    let pages_dir = parts.pages_dir.clone();
    let database_path = parts.database_path.to_path_buf();
    let walked = tokio::task::spawn_blocking(move || {
        walk_parts(
            &media_dir,
            &pages_dir,
            &database_path,
            &trashed_html,
            &trashed_media,
        )
    })
    .await
    .context("the storage walk stopped")?;

    // The old revisions are stored inside the HTML folders and the
    // database: carved out of them so no byte counts twice.
    let mut found = Parts {
        html: walked.html.saturating_sub(revisions.html),
        database: walked.database.saturating_sub(revisions.text),
        revisions: revisions.total(),
        ..walked
    };
    let sum = found
        .images
        .saturating_add(found.html)
        .saturating_add(found.trash)
        .saturating_add(found.revisions)
        .saturating_add(found.database);
    found.other = disk.used.saturating_sub(sum);
    // A failed orphan walk only leaves the tool's estimate unknown.
    let orphans = crate::services::cleanup::orphans::totals(
        parts.db,
        crate::services::cleanup::orphans::Roots {
            media: parts.media_dir.clone(),
            pages: parts.pages_dir.clone(),
            themes: parts.data_dir.join("themes"),
        },
    )
    .await
    .inspect_err(
        |err| tracing::warn!(error = %format!("{err:#}"), "storage: the orphan walk failed"),
    )
    .ok();
    Ok(Snapshot {
        disk,
        level: level(&disk),
        parts: Some(found),
        orphans,
        measured_at: jiff::Timestamp::now().to_string(),
    })
}

/// Read only the disk, keeping the parts and orphans of the last full
/// [`measure`] (their `other` follows the new disk use): the folder walks
/// are what costs, the disk read is one system call.
pub async fn measure_disk(parts: &StorageParts<'_>) -> anyhow::Result<Snapshot> {
    let disk = read_disk(parts).context("cannot read the data disk")?;
    let previous = cached(parts).await;
    let (found, orphans) = previous.map_or((None, None), |snap| (snap.parts, snap.orphans));
    let found = found.map(|mut found| {
        let sum = found
            .images
            .saturating_add(found.html)
            .saturating_add(found.trash)
            .saturating_add(found.revisions)
            .saturating_add(found.database);
        found.other = disk.used.saturating_sub(sum);
        found
    });
    Ok(Snapshot {
        disk,
        level: level(&disk),
        parts: found,
        orphans,
        measured_at: jiff::Timestamp::now().to_string(),
    })
}

/// The file parts (`revisions` and `other` left at 0).
fn walk_parts(
    media_dir: &Path,
    pages_dir: &Path,
    database_path: &Path,
    trashed_html: &[i64],
    trashed_media: &[String],
) -> Parts {
    let media_total = dir_size(media_dir);
    let mut media_trash = 0u64;
    for path in trashed_media {
        for file in files_of(path) {
            media_trash = media_trash.saturating_add(file_size(&media_dir.join(file)));
        }
    }

    // pages/<post_id>/…: sizes per post folder.
    let mut per_post: HashMap<String, u64> = HashMap::new();
    let mut pages_total = 0u64;
    if let Ok(entries) = std::fs::read_dir(pages_dir) {
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let size = if kind.is_dir() {
                dir_size(&entry.path())
            } else if kind.is_file() {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            pages_total = pages_total.saturating_add(size);
            per_post.insert(entry.file_name().to_string_lossy().into_owned(), size);
        }
    }
    let trashed: HashSet<String> = trashed_html.iter().map(i64::to_string).collect();
    let html_trash: u64 = per_post
        .iter()
        .filter(|(name, _)| trashed.contains(*name))
        .map(|(_, size)| *size)
        .sum();

    let database = database_bytes(database_path);

    Parts {
        images: media_total.saturating_sub(media_trash),
        html: pages_total.saturating_sub(html_trash),
        trash: media_trash.saturating_add(html_trash),
        database,
        ..Parts::default()
    }
}

/// The bytes of the database: the main file with its `-wal` and `-shm`
/// (0 for a missing file). The one measure of the database's size: the
/// storage parts, "Largest files" and "Compact the database" use it.
pub(crate) fn database_bytes(path: &Path) -> u64 {
    let mut total = file_size(path);
    for suffix in ["-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        total = total.saturating_add(file_size(Path::new(&name)));
    }
    total
}

/// The size of a regular file (0 for anything else or a missing file);
/// a symlink is not followed.
fn file_size(path: &Path) -> u64 {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => meta.len(),
        _ => 0,
    }
}

/// The bytes of the regular files below `dir`, symlinks not followed.
/// Unreadable entries count as 0.
pub(crate) fn dir_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            // `file_type` does not follow a symlink.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
    total
}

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

/// Keep `snap` in memory and in the `storage_snapshot` setting.
pub async fn store(parts: &StorageParts<'_>, snap: Snapshot) -> anyhow::Result<()> {
    repo::settings::set(&parts.db.write, SNAPSHOT_KEY, &snap).await?;
    *parts.snapshot.write().unwrap_or_else(|p| p.into_inner()) = Some(snap);
    Ok(())
}

/// The last snapshot: from memory, else the stored setting (an unreadable
/// setting is logged and ignored).
pub async fn cached(parts: &StorageParts<'_>) -> Option<Snapshot> {
    if let Some(snap) = parts
        .snapshot
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
    {
        return Some(snap);
    }
    let snap = load(parts.db).await?;
    *parts.snapshot.write().unwrap_or_else(|p| p.into_inner()) = Some(snap.clone());
    Some(snap)
}

/// The stored snapshot, if any and readable.
pub(crate) async fn load(db: &Db) -> Option<Snapshot> {
    match repo::settings::get::<Snapshot>(&db.read, SNAPSHOT_KEY).await {
        Ok(snap) => snap,
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "ignoring the stored storage snapshot");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    /// A reading of `total` bytes with `used_permyriad` / 10 000 used.
    fn at(total: u64, used_permyriad: u64) -> DiskUsage {
        let used = total / 10_000 * used_permyriad;
        DiskUsage::new(total, total - used)
    }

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

    #[test]
    fn levels_at_every_boundary() {
        let total = 1000 * GB;
        assert_eq!(level(&at(total, 7_999)), Level::Ok);
        assert_eq!(level(&at(total, 8_000)), Level::Warning);
        assert_eq!(level(&at(total, 8_999)), Level::Warning);
        assert_eq!(level(&at(total, 9_000)), Level::Critical);
        assert_eq!(level(&at(total, 9_499)), Level::Critical);
        assert_eq!(level(&at(total, 9_500)), Level::Blocked);
    }

    #[test]
    fn the_level_uses_the_exact_ratio() {
        // 79.9999… % is still ok, though it is close to 80.
        let usage = DiskUsage::new(1000 * GB, 200 * GB + 1);
        assert_eq!(level(&usage), Level::Ok);
        assert_eq!(usage.percent(), 79);
    }

    #[test]
    fn little_free_space_is_blocked_whatever_the_percent() {
        assert_eq!(
            level(&DiskUsage::new(998_000_000, 499_000_000)),
            Level::Blocked
        );
        assert_eq!(
            level(&DiskUsage::new(1_000_000_000, 500_000_000)),
            Level::Ok
        );
    }

    #[test]
    fn percent_is_floored() {
        assert_eq!(at(1000 * GB, 8_290).percent(), 82);
        assert_eq!(DiskUsage::new(40 * GB, 7_200_000_000).percent(), 82);
    }

    #[test]
    fn an_empty_total_is_ok_and_zero_percent() {
        let usage = DiskUsage::new(0, 0);
        assert_eq!(usage.percent(), 0);
        assert_eq!(level(&usage), Level::Ok);
    }

    #[test]
    fn a_snapshot_stored_before_orphans_were_counted_still_reads() {
        let old = r#"{"disk":{"total":100,"free":40,"used":60},"level":"ok","parts":null,"measured_at":"2026-12-11T00:00:00Z"}"#;
        let snap: Snapshot = serde_json::from_str(old).unwrap();
        assert_eq!(snap.orphans, None);
    }

    #[test]
    fn level_codes_round_trip() {
        for l in [Level::Ok, Level::Warning, Level::Critical, Level::Blocked] {
            assert_eq!(Level::from_code(l.code()), Some(l));
            assert_eq!(
                serde_json::to_string(&l).unwrap(),
                format!("\"{}\"", l.code())
            );
        }
        assert_eq!(Level::from_code("nope"), None);
        assert!(Level::Ok < Level::Warning && Level::Critical < Level::Blocked);
    }

    #[test]
    fn the_real_disk_can_be_read() {
        let usage = disk_usage(Path::new(".")).unwrap();
        assert!(usage.total > 0);
        assert_eq!(usage.used, usage.total - usage.free);
    }
}
