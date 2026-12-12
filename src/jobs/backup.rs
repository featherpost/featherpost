//! The backup job: wakes every minute and on `backup_wake`. It runs a
//! manual backup when "Back up now" asked for one, the scheduled backup
//! when a slot is due (a missed slot once, 5 minutes after start-up), the
//! weekly restore check after a scheduled backup, and the stale and "no
//! backup place" alerts.

use std::sync::atomic::Ordering;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval};

use crate::services::backup::check::check;
use crate::services::backup::remote::Remote;
use crate::services::backup::run::{RunKind, RunOutcome, run};
use crate::services::backup::{self, BackupError, BackupParts, BackupSource, alerts};

/// Time between looks.
const PERIOD: Duration = Duration::from_secs(60);
/// A slot missed while the blog was stopped runs this long after start-up.
pub const CATCH_UP_DELAY: SignedDuration = SignedDuration::from_mins(5);

/// A failure the tests inject at the start of a look.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
enum Hook {
    Panic,
    Fail,
}

#[cfg(test)]
thread_local! {
    static TICK_HOOK: std::cell::Cell<Option<Hook>> = const { std::cell::Cell::new(None) };
}

/// How long the same failure of a look is logged only at debug level.
const QUIET_REPEAT: Duration = Duration::from_secs(60 * 60);

/// The failures of the looks, so that one that repeats every minute (the
/// database unreachable, say) is logged as an error once an hour.
#[derive(Default)]
struct ErrorLog {
    last: Option<(String, std::time::Instant)>,
}

impl ErrorLog {
    /// Whether `text`, failing at `now`, is logged as an error: it differs
    /// from the last failure, or that one was logged an hour ago or more.
    fn loud(&mut self, text: &str, now: std::time::Instant) -> bool {
        if let Some((last, at)) = &self.last
            && last == text
            && now.duration_since(*at) < QUIET_REPEAT
        {
            return false;
        }
        self.last = Some((text.to_string(), now));
        true
    }

    /// A look went well: the next failure is news.
    fn clear(&mut self) {
        self.last = None;
    }
}

/// One look at `now`, for a job started at `started_at`. The stale alert
/// is looked at even when an earlier step failed.
pub async fn tick(
    parts: &BackupParts<'_>,
    started_at: Timestamp,
    now: Timestamp,
) -> anyhow::Result<()> {
    match open(parts, now).await {
        Ok(Some(remote)) => tick_with(parts, remote.as_ref(), started_at, now).await,
        Ok(None) => Ok(()),
        Err(err) => with_stale(parts, now, Err(err)).await,
    }
}

/// The destination's client; `None` when none is usable (after the "no
/// backup place" notice, and dropping a "Back up now" asked for meanwhile,
/// so it does not fire once a destination is set up later).
async fn open(parts: &BackupParts<'_>, now: Timestamp) -> anyhow::Result<Option<Box<dyn Remote>>> {
    #[cfg(test)]
    match TICK_HOOK.take() {
        Some(Hook::Panic) => panic!("injected tick panic"),
        Some(Hook::Fail) => anyhow::bail!("injected tick failure"),
        None => {}
    }
    backup::sync_configured_at(parts, now).await?;
    let Some(destination) = backup::active(parts).await? else {
        parts.manual.store(false, Ordering::Release);
        alerts::notify_unconfigured(parts).await?;
        return Ok(None);
    };
    Ok(Some(backup::open_remote(parts, destination)?))
}

/// The stale alert after the other steps of a look, whatever their
/// `result`.
async fn with_stale(
    parts: &BackupParts<'_>,
    now: Timestamp,
    result: anyhow::Result<()>,
) -> anyhow::Result<()> {
    let stale = alerts::notify_stale(parts, now).await;
    result.and(stale.map(drop))
}

/// [`tick`] once a destination is usable, through `remote`.
async fn tick_with(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    started_at: Timestamp,
    now: Timestamp,
) -> anyhow::Result<()> {
    let result = runs(parts, remote, started_at, now).await;
    with_stale(parts, now, result).await
}

/// The manual run, the scheduled run and the restore check that are due.
async fn runs(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    started_at: Timestamp,
    now: Timestamp,
) -> anyhow::Result<()> {
    if parts.manual.swap(false, Ordering::AcqRel) {
        let outcome = run(parts, remote, RunKind::Manual, None, now).await;
        if matches!(outcome, Err(BackupError::Busy)) {
            // A cleanup or an export holds the turn: asked again at the
            // next look.
            parts.manual.store(true, Ordering::Release);
        }
        finished(parts, outcome).await?;
    }
    if now >= started_at + CATCH_UP_DELAY && backup::scheduled_due(parts, now).await? {
        let outcome = run(parts, remote, RunKind::Scheduled, None, now).await;
        if !matches!(outcome, Err(BackupError::Busy)) {
            backup::record_scheduled_attempt(parts.db, now).await?;
        }
        if finished(parts, outcome).await? && backup::check_due(parts.db, now).await? {
            match check(parts, remote, now).await {
                // The network cut it off: checked again after the next
                // scheduled backup, without an alert.
                Ok(outcome) if outcome.code == Some(BackupError::Network.code()) => {}
                Ok(outcome) => alerts::notify_check(parts, &outcome).await?,
                // No backup to check yet, or the turn is taken: next time.
                Err(BackupError::NotConfigured | BackupError::Busy) => {}
                Err(err) => return Err(err.into()),
            }
        }
    }
    Ok(())
}

/// Raise the alert of a failed run; returns whether the run was good
/// (a success or a skip).
async fn finished(
    parts: &BackupParts<'_>,
    outcome: Result<RunOutcome, BackupError>,
) -> anyhow::Result<bool> {
    match outcome {
        Ok(RunOutcome::Success { .. } | RunOutcome::Skipped { .. }) => Ok(true),
        Ok(RunOutcome::Failed { run_id, code }) => {
            if let Some(row) = backup::run_row(parts.db, run_id).await? {
                alerts::notify_failure(parts, &row, code).await?;
            }
            Ok(false)
        }
        Err(BackupError::Busy | BackupError::NotConfigured) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// Look every minute and when woken, until `stop` turns true (or its
/// sender is dropped). A look is not raced with `stop`: a run or check in
/// progress goes on until it ends or the process exits, and a run cut off
/// that way is marked interrupted at the next start. A look that panics
/// or fails is logged (the same failure as an error once an hour) and the
/// next one goes on.
pub fn spawn<S: BackupSource + Send + Sync + 'static>(
    state: S,
    mut stop: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let started_at = Timestamp::now();
        let mut timer = interval(PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut errors = ErrorLog::default();
        loop {
            {
                let parts = state.backup_parts();
                tokio::select! {
                    _ = timer.tick() => {}
                    () = parts.wake.notified() => {}
                    changed = stop.changed() => {
                        if changed.is_err() || *stop.borrow() { break; }
                        continue;
                    }
                }
            }
            let parts = state.backup_parts();
            let failure =
                match backup::catch_panic(tick(&parts, started_at, Timestamp::now())).await {
                    Some(Ok(())) => None,
                    Some(Err(err)) => Some(format!("{err:#}")),
                    None => Some("a look panicked".to_string()),
                };
            match failure {
                None => errors.clear(),
                Some(text) if errors.loud(&text, std::time::Instant::now()) => {
                    tracing::error!(error = %text, "backup: the job failed");
                }
                Some(text) => tracing::debug!(error = %text, "backup: the job failed again"),
            }
            if *stop.borrow() {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppState;
    use crate::config::Config;
    use crate::repo;
    use crate::services::backup::EVERY_HOURS_KEY;
    use crate::services::backup::remote::test_support::FsRemote;
    use crate::services::notifications::{ALERT_TELEGRAM_CHAT_KEY, ALERT_TELEGRAM_ENABLED_KEY};

    const S3_VARS: &[(&str, &str)] = &[
        ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
        ("BACKUP_S3_BUCKET", "b"),
        ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
        ("BACKUP_S3_SECRET_KEY", "secret-key"),
        ("TELEGRAM_BOT_TOKEN", "123456:token"),
    ];

    struct Env {
        _dir: tempfile::TempDir,
        state: AppState,
        remote: FsRemote,
    }

    /// A blog in `zone` with S3 and Telegram alerts on (or nothing set up
    /// when `vars` is empty).
    async fn env(vars: &[(&str, &str)], zone: &str) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let cfg = Config::from_lookup(|key| {
            if key == "DATA_DIR" {
                return Some(data.clone());
            }
            vars.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
        .unwrap();
        let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        let state = AppState::start(cfg, db).await.unwrap();
        let w = &state.db.write;
        repo::settings::set(w, "site_timezone", zone).await.unwrap();
        repo::settings::set(w, ALERT_TELEGRAM_ENABLED_KEY, &true)
            .await
            .unwrap();
        repo::settings::set(w, ALERT_TELEGRAM_CHAT_KEY, "42")
            .await
            .unwrap();
        let remote = FsRemote::new(dir.path().join("remote"));
        Env {
            _dir: dir,
            state,
            remote,
        }
    }

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn long_ago() -> Timestamp {
        at("2020-01-01T00:00:00Z")
    }

    impl Env {
        async fn tick(&self, started_at: Timestamp, now: Timestamp) {
            tick_with(&self.state.backup_parts(), &self.remote, started_at, now)
                .await
                .unwrap();
        }

        async fn set(&self, key: &str, value: &str) {
            repo::settings::set(&self.state.db.write, key, value)
                .await
                .unwrap();
        }

        async fn schedule(&self, every: u8, start: &str) {
            repo::settings::set(&self.state.db.write, EVERY_HOURS_KEY, &every)
                .await
                .unwrap();
            self.set(backup::START_KEY, start).await;
        }

        async fn count(&self, sql: &str, bind: &str) -> i64 {
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
                .bind(bind)
                .fetch_one(&self.state.db.read)
                .await
                .unwrap()
        }

        async fn runs(&self, kind: &str) -> i64 {
            self.count("SELECT COUNT(*) FROM backup_runs WHERE kind = ?", kind)
                .await
        }

        async fn notes(&self, kind: &str) -> i64 {
            self.count("SELECT COUNT(*) FROM notifications WHERE kind = ?", kind)
                .await
        }

        async fn deliveries(&self, kind: &str) -> i64 {
            self.count(
                "SELECT COUNT(*) FROM notification_deliveries d \
                 JOIN notifications n ON n.id = d.notification_id WHERE n.kind = ?",
                kind,
            )
            .await
        }
    }

    #[tokio::test]
    async fn catch_up_runs_once_after_5_minutes() {
        let e = env(S3_VARS, "UTC").await;
        e.schedule(6, "03:00").await;
        // The last attempt was at 03:00 the day before: the 09:00, 15:00,
        // 21:00 and 03:00 slots were missed.
        let start = at("2026-12-12T04:00:00Z");
        e.set(backup::LAST_SCHEDULED_AT_KEY, "2026-12-11T03:00:00.000Z")
            .await;
        for minute in [0, 1, 4] {
            e.tick(start, start + SignedDuration::from_mins(minute))
                .await;
        }
        assert_eq!(e.runs("scheduled").await, 0, "not before 5 minutes");
        for minute in [5, 6, 10, 60] {
            e.tick(start, start + SignedDuration::from_mins(minute))
                .await;
        }
        assert_eq!(e.runs("scheduled").await, 1);
        // The next slot runs on time.
        e.tick(start, at("2026-12-12T09:00:00Z")).await;
        assert_eq!(e.runs("scheduled").await, 2);
    }

    #[tokio::test]
    async fn slot_during_export_runs_once_the_turn_is_free() {
        let e = env(S3_VARS, "UTC").await;
        e.schedule(24, "03:00").await;
        e.set(backup::LAST_SCHEDULED_AT_KEY, "2026-12-11T03:00:00.000Z")
            .await;
        let w = &e.state.db.write;
        let export = repo::backups::insert_run(w, "export", "download", None)
            .await
            .unwrap()
            .unwrap();
        let slot = at("2026-12-12T03:00:00Z");
        for minute in [0, 1, 2] {
            e.tick(long_ago(), slot + SignedDuration::from_mins(minute))
                .await;
        }
        // Refused while the export holds the turn, and not counted as tried.
        assert_eq!(e.runs("scheduled").await, 0);
        let last: Option<String> =
            repo::settings::get(&e.state.db.read, backup::LAST_SCHEDULED_AT_KEY)
                .await
                .unwrap();
        assert_eq!(last.as_deref(), Some("2026-12-11T03:00:00.000Z"));

        let counts = repo::backups::RunCounts::default();
        repo::backups::finish_run(w, export, "success", &counts, None, None)
            .await
            .unwrap();
        e.tick(long_ago(), slot + SignedDuration::from_mins(3))
            .await;
        assert_eq!(e.runs("scheduled").await, 1);
        // Once only: the slot is now attempted.
        e.tick(long_ago(), slot + SignedDuration::from_mins(4))
            .await;
        assert_eq!(e.runs("scheduled").await, 1);
    }

    #[tokio::test]
    async fn dst_gap_slot_runs_once() {
        let e = env(S3_VARS, "America/New_York").await;
        e.schedule(24, "02:30").await;
        e.set(backup::LAST_SCHEDULED_AT_KEY, "2026-03-07T08:00:00.000Z")
            .await;
        // 8 March 2026: 02:30 does not exist; it runs at 03:30 EDT (07:30Z).
        let mut now = at("2026-03-08T05:00:00Z");
        while now < at("2026-03-08T14:00:00Z") {
            e.tick(long_ago(), now).await;
            let want = i64::from(now >= at("2026-03-08T07:30:00Z"));
            assert_eq!(e.runs("scheduled").await, want, "at {now}");
            now += SignedDuration::from_mins(10);
        }
    }

    #[tokio::test]
    async fn check_runs_weekly_after_backup() {
        let e = env(S3_VARS, "UTC").await;
        e.schedule(24, "03:00").await;
        let first = at("2026-12-01T03:00:00Z");
        let mut checks = Vec::new();
        for day in 0..10 {
            let now = first + SignedDuration::from_hours(24 * day);
            e.tick(long_ago(), now).await;
            // A look later the same day runs nothing more.
            e.tick(long_ago(), now + SignedDuration::from_hours(1))
                .await;
            checks.push(e.runs("restore_check").await);
        }
        assert_eq!(e.runs("scheduled").await, 10);
        // The first backup is checked, then a week later.
        assert_eq!(checks, [1, 1, 1, 1, 1, 1, 1, 2, 2, 2]);
        assert_eq!(e.notes("backup.check_ok").await, 2);
        assert_eq!(e.deliveries("backup.check_ok").await, 0);
    }

    #[tokio::test]
    async fn check_cut_off_by_the_network_is_retried_without_alert() {
        let e = env(S3_VARS, "UTC").await;
        e.schedule(24, "03:00").await;
        let first = at("2026-12-01T03:00:00Z");
        *e.remote.fail_on.lock().unwrap() = Some(("get manifests/".into(), BackupError::Network));
        e.tick(long_ago(), first).await;
        assert_eq!(e.runs("restore_check").await, 1);
        assert_eq!(e.notes("backup.check_failed").await, 0);
        let last: Option<String> = repo::settings::get(&e.state.db.read, backup::LAST_CHECK_AT_KEY)
            .await
            .unwrap();
        assert_eq!(last, None);
        // The next backup is checked again, not a week later.
        e.tick(long_ago(), first + SignedDuration::from_hours(24))
            .await;
        assert_eq!(e.runs("restore_check").await, 2);
        assert_eq!(e.notes("backup.check_ok").await, 1);
    }

    #[tokio::test]
    async fn stale_alert_once_then_cleared() {
        let e = env(S3_VARS, "UTC").await;
        let t0 = at("2026-12-12T10:00:00Z");
        e.set(backup::CONFIGURED_AT_KEY, "2026-12-11T09:00:00.000Z")
            .await;
        // No scheduled run in this test.
        e.set(backup::LAST_SCHEDULED_AT_KEY, "2027-01-01T00:00:00.000Z")
            .await;
        e.tick(t0, t0).await;
        e.tick(t0, t0 + SignedDuration::from_mins(1)).await;
        assert_eq!(e.notes("backup.stale").await, 1);
        assert_eq!(e.deliveries("backup.stale").await, 1);
        // A good run ("Back up now") clears it.
        e.state.backup_manual.store(true, Ordering::Release);
        e.tick(t0, t0 + SignedDuration::from_mins(2)).await;
        assert_eq!(e.runs("manual").await, 1);
        assert!(!e.state.backup_manual.load(Ordering::Acquire));
        e.tick(t0, t0 + SignedDuration::from_hours(23)).await;
        assert_eq!(e.notes("backup.stale").await, 1);
        // A day after that good run: again.
        e.tick(t0, t0 + SignedDuration::from_hours(25)).await;
        e.tick(t0, t0 + SignedDuration::from_hours(26)).await;
        assert_eq!(e.notes("backup.stale").await, 2);
    }

    #[tokio::test]
    async fn repeated_failure_sends_outside_once() {
        let e = env(S3_VARS, "UTC").await;
        e.schedule(6, "03:00").await;
        e.set(backup::LAST_SCHEDULED_AT_KEY, "2026-12-12T03:00:00.000Z")
            .await;
        for slot in ["2026-12-12T09:00:00Z", "2026-12-12T15:00:00Z"] {
            *e.remote.fail_on.lock().unwrap() =
                Some(("put".into(), BackupError::DriveUnauthorized));
            e.tick(long_ago(), at(slot)).await;
        }
        assert_eq!(e.runs("scheduled").await, 2);
        assert_eq!(e.notes("backup.failed").await, 2);
        assert_eq!(e.deliveries("backup.failed").await, 1);
        let (severity, params): (String, String) = sqlx::query_as(
            "SELECT severity, params FROM notifications WHERE kind = 'backup.failed' LIMIT 1",
        )
        .fetch_one(&e.state.db.read)
        .await
        .unwrap();
        assert_eq!(severity, "critical");
        let params: serde_json::Value = serde_json::from_str(&params).unwrap();
        assert_eq!(params["code"], "drive_unauthorized");
        assert!(params["run_id"].is_i64() && params["time"].is_string());
        // Another code is news: sent outside again.
        *e.remote.fail_on.lock().unwrap() = Some(("put".into(), BackupError::Network));
        e.tick(long_ago(), at("2026-12-12T21:00:00Z")).await;
        assert_eq!(e.notes("backup.failed").await, 3);
        assert_eq!(e.deliveries("backup.failed").await, 2);
    }

    #[tokio::test]
    async fn a_panicking_tick_does_not_stop_the_job() {
        let e = env(&[("TELEGRAM_BOT_TOKEN", "123456:token")], "UTC").await;
        // The first look (at once) panics; the next one still runs.
        TICK_HOOK.set(Some(Hook::Panic));
        let (stop_tx, stop_rx) = watch::channel(false);
        let job = spawn(e.state.clone(), stop_rx);
        let mut waited = 0;
        while TICK_HOOK.get().is_some() && waited < 500 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            waited += 1;
        }
        e.state.backup_wake.notify_one();
        let mut waited = 0;
        while e.notes("backup.unconfigured").await == 0 && waited < 500 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            waited += 1;
        }
        assert_eq!(e.notes("backup.unconfigured").await, 1);
        stop_tx.send(true).unwrap();
        job.await.unwrap();
    }

    #[tokio::test]
    async fn stale_raised_when_an_earlier_step_fails() {
        let e = env(S3_VARS, "UTC").await;
        let now = at("2026-12-12T10:00:00Z");
        e.set(backup::CONFIGURED_AT_KEY, "2026-12-11T09:00:00.000Z")
            .await;
        TICK_HOOK.set(Some(Hook::Fail));
        let result = tick(&e.state.backup_parts(), now, now).await;
        assert!(result.is_err());
        assert_eq!(e.notes("backup.stale").await, 1);
    }

    #[tokio::test]
    async fn manual_request_dropped_without_a_destination() {
        let e = env(&[("TELEGRAM_BOT_TOKEN", "123456:token")], "UTC").await;
        e.state.backup_manual.store(true, Ordering::Release);
        let now = at("2026-12-12T10:00:00Z");
        tick(&e.state.backup_parts(), now, now).await.unwrap();
        assert!(!e.state.backup_manual.load(Ordering::Acquire));
    }

    #[test]
    fn same_error_logged_once_an_hour() {
        let mut log = ErrorLog::default();
        let t0 = std::time::Instant::now();
        assert!(log.loud("boom", t0));
        assert!(!log.loud("boom", t0 + Duration::from_secs(60)));
        assert!(log.loud("other", t0 + Duration::from_secs(120)));
        assert!(!log.loud("other", t0 + Duration::from_secs(180)));
        assert!(log.loud("other", t0 + Duration::from_secs(120 + 3600)));
        log.clear();
        assert!(log.loud("other", t0 + Duration::from_secs(120 + 3601)));
    }

    #[tokio::test]
    async fn unconfigured_notice_once() {
        let e = env(&[("TELEGRAM_BOT_TOKEN", "123456:token")], "UTC").await;
        let now = at("2026-12-12T10:00:00Z");
        for minute in 0..3 {
            tick(
                &e.state.backup_parts(),
                now,
                now + SignedDuration::from_mins(minute),
            )
            .await
            .unwrap();
        }
        assert_eq!(e.notes("backup.unconfigured").await, 1);
        assert_eq!(e.deliveries("backup.unconfigured").await, 0);
        assert_eq!(e.notes("backup.stale").await, 0);
    }
}
