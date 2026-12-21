//! Hourly housekeeping: expired sessions, WAL checkpoint, orphaned
//! temporary folders, expired import sessions, notifications and dead
//! invite or reset links older than 90 days, and the daily and weekly
//! database checks.

use std::path::PathBuf;
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::db::Db;
use crate::services;
use crate::services::notifications::{self, NotifyParts, NotifySource};

/// Time between runs.
const PERIOD: Duration = Duration::from_secs(3600);
/// Wait before the first run, so startup migrations and the backup finish first.
const FIRST_DELAY: Duration = Duration::from_secs(60);

const DAILY: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);
const WEEKLY: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 7);

/// When the daily and weekly steps last succeeded. A failed step stays due
/// and is tried again on the next run.
#[derive(Default)]
pub struct Schedule {
    pub last_daily: Option<jiff::Timestamp>,
    pub last_weekly: Option<jiff::Timestamp>,
}

/// The data folders an interrupted upload can leave `.tmp-*` folders in
/// (see `AppState::data_dirs`).
#[derive(Clone, Debug)]
pub struct DataDirs {
    /// `DATA_DIR/pages`.
    pub pages: PathBuf,
    /// `DATA_DIR/themes`.
    pub themes: PathBuf,
    /// `DATA_DIR/media`.
    pub media: PathBuf,
    /// `DATA_DIR/tmp`.
    pub tmp: PathBuf,
}

impl DataDirs {
    /// The folders whose direct `.tmp-*` children are swept.
    fn swept(&self) -> Vec<PathBuf> {
        vec![
            self.pages.clone(),
            self.themes.clone(),
            self.media.clone(),
            self.tmp.clone(),
        ]
    }
}

/// What one run did.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub sessions_removed: u64,
    /// Orphaned `.tmp-*` folders removed.
    pub temp_removed: u64,
    /// Expired import sessions removed.
    pub imports_removed: u64,
    /// Notifications older than 90 days removed (with their deliveries).
    pub notifications_removed: u64,
    /// Used, revoked or expired invite and reset links older than 90 days
    /// removed.
    pub links_removed: u64,
    /// Old audit rows removed (daily): sign-in failures after 90 days,
    /// the rest after six months.
    pub audit_removed: u64,
    /// Referrer rows of page views removed (daily), after 400 days.
    pub referrers_removed: u64,
    pub checkpointed: bool,
    pub optimized: bool,
    /// `None` when the weekly check was not due.
    pub integrity_ok: Option<bool>,
    /// Steps that returned an error (logged, and the others still ran).
    pub failures: u32,
}

fn due(last: Option<jiff::Timestamp>, now: jiff::Timestamp, every: jiff::SignedDuration) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= every)
}

/// One maintenance pass at `now`: purge sessions, sweep temporary folders
/// older than an hour, expired import sessions, notifications, backup runs
/// and dead account links older than 90 days, and checkpoint every time,
/// optimize daily, check integrity weekly. A failing step is logged and counted; the remaining
/// steps still run.
pub async fn run(
    db: &Db,
    dirs: &DataDirs,
    now: jiff::Timestamp,
    schedule: &mut Schedule,
) -> Report {
    let mut report = Report::default();

    match services::auth::purge_expired_sessions(db, now).await {
        Ok(n) => report.sessions_removed = n,
        Err(err) => {
            tracing::warn!(%err, "maintenance: purging sessions failed");
            report.failures += 1;
        }
    }
    let swept = dirs.swept();
    let since_epoch = now.duration_since(jiff::Timestamp::UNIX_EPOCH);
    let at = std::time::UNIX_EPOCH + Duration::try_from(since_epoch).unwrap_or_default();
    // Each folder is logged by the sweep itself; only a crash counts here.
    match tokio::task::spawn_blocking(move || services::staging::sweep_temp(&swept, at)).await {
        Ok(n) => report.temp_removed = n,
        Err(err) => {
            tracing::warn!(%err, "maintenance: sweeping temporary folders failed");
            report.failures += 1;
        }
    }
    report.imports_removed = services::import::sweep(&dirs.tmp, now).await;
    let cutoff = now - services::notifications::KEEP;
    match services::notifications::purge_older_than(db, cutoff).await {
        Ok(n) => report.notifications_removed = n,
        Err(err) => {
            tracing::warn!(%err, "maintenance: purging old notifications failed");
            report.failures += 1;
        }
    }
    match services::accounts::purge_links(db, now).await {
        Ok(n) => report.links_removed = n,
        Err(err) => {
            tracing::warn!(%err, "maintenance: purging old account links failed");
            report.failures += 1;
        }
    }
    if let Err(err) = services::backup::purge_old_runs(db, now).await {
        tracing::warn!(%err, "maintenance: purging old backup runs failed");
        report.failures += 1;
    }
    match db.checkpoint().await {
        Ok(()) => report.checkpointed = true,
        Err(err) => {
            tracing::warn!(%err, "maintenance: WAL checkpoint failed");
            report.failures += 1;
        }
    }
    if due(schedule.last_daily, now, DAILY) {
        match services::auth::purge_old_audit(db, now).await {
            Ok(n) => report.audit_removed = n,
            Err(err) => {
                tracing::warn!(%err, "maintenance: purging old audit rows failed");
                report.failures += 1;
            }
        }
        match services::views::purge_referrers(db, now).await {
            Ok(n) => report.referrers_removed = n,
            Err(err) => {
                tracing::warn!(%err, "maintenance: purging old referrers failed");
                report.failures += 1;
            }
        }
        match db.optimize().await {
            Ok(()) => {
                schedule.last_daily = Some(now);
                report.optimized = true;
            }
            Err(err) => {
                tracing::warn!(%err, "maintenance: PRAGMA optimize failed");
                report.failures += 1;
            }
        }
    }
    if due(schedule.last_weekly, now, WEEKLY) {
        match db.integrity_check().await {
            Ok(ok) => {
                schedule.last_weekly = Some(now);
                if !ok {
                    tracing::error!("maintenance: database integrity check failed");
                }
                report.integrity_ok = Some(ok);
            }
            Err(err) => {
                tracing::warn!(%err, "maintenance: integrity check failed to run");
                report.failures += 1;
            }
        }
    }
    if report.sessions_removed > 0 {
        tracing::info!(
            removed = report.sessions_removed,
            "expired sessions removed"
        );
    }
    report
}

/// Tell the administrators what a run found that needs a person: a failed
/// database check raises a critical notice, sent by email and Telegram
/// too, since a damaged database only gets worse while the blog runs.
pub async fn alert(parts: &NotifyParts<'_>, report: &Report) -> anyhow::Result<()> {
    if report.integrity_ok == Some(false) {
        notifications::raise_system(
            parts,
            notifications::INTEGRITY_KIND,
            notifications::Severity::Critical,
            &serde_json::json!({}),
            true,
        )
        .await?;
    }
    Ok(())
}

/// Run hourly, the first time 60 s after start, until `shutdown` turns true
/// (or its sender is dropped).
pub fn spawn<S: NotifySource + Send + Sync + 'static>(
    db: Db,
    dirs: DataDirs,
    notify: S,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut schedule = Schedule::default();
        let mut timer = interval_at(Instant::now() + FIRST_DELAY, PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    let turn = async {
                        let report = run(&db, &dirs, jiff::Timestamp::now(), &mut schedule).await;
                        alert(&notify.notify_parts(), &report).await
                    };
                    if let Some(Err(err)) = super::guarded("maintenance", turn).await {
                        tracing::error!(error = %format!("{err:#}"), "maintenance: the alert failed");
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn purges_backup_runs_older_than_90_days() {
        let (dir, db) = crate::db::test_db().await;
        let dirs = DataDirs {
            pages: dir.path().join("pages"),
            themes: dir.path().join("themes"),
            media: dir.path().join("media"),
            tmp: dir.path().join("tmp"),
        };
        let now = jiff::Timestamp::now();
        for (age_days, status) in [(100, "failed"), (89, "failed"), (100, "running")] {
            let at = crate::db::timestamp(now - jiff::SignedDuration::from_hours(24 * age_days));
            sqlx::query(
                "INSERT INTO backup_runs (kind, status, destination, started_at) \
                 VALUES ('scheduled', ?, 's3', ?)",
            )
            .bind(status)
            .bind(at)
            .execute(&db.write)
            .await
            .unwrap();
        }
        let report = run(&db, &dirs, now, &mut Schedule::default()).await;
        assert_eq!(report.failures, 0);
        let left: Vec<(i64, String)> =
            sqlx::query_as("SELECT id, status FROM backup_runs ORDER BY id")
                .fetch_all(&db.read)
                .await
                .unwrap();
        assert_eq!(
            left,
            vec![(2, "failed".to_string()), (3, "running".to_string())]
        );
    }

    #[tokio::test]
    async fn purges_dead_account_links_older_than_90_days() {
        let (dir, db) = crate::db::test_db().await;
        let dirs = DataDirs {
            pages: dir.path().join("pages"),
            themes: dir.path().join("themes"),
            media: dir.path().join("media"),
            tmp: dir.path().join("tmp"),
        };
        let now = jiff::Timestamp::now();
        let old = crate::db::timestamp(now - jiff::SignedDuration::from_hours(24 * 100));
        for (hash, revoked) in [("dead", Some(old.clone())), ("live", None)] {
            sqlx::query(
                "INSERT INTO account_links (kind, token_hash, created_at, expires_at, revoked_at) \
                 VALUES ('invite', ?, ?, '2999-01-01T00:00:00.000Z', ?)",
            )
            .bind(hash)
            .bind(&old)
            .bind(revoked)
            .execute(&db.write)
            .await
            .unwrap();
        }
        let report = run(&db, &dirs, now, &mut Schedule::default()).await;
        assert_eq!((report.failures, report.links_removed), (0, 1));
        let left: Vec<String> = sqlx::query_scalar("SELECT token_hash FROM account_links")
            .fetch_all(&db.read)
            .await
            .unwrap();
        assert_eq!(left, ["live"]);
    }
}
