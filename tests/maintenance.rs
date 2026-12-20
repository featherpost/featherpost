//! The maintenance job: session purge, checkpoint, daily and weekly steps.

mod common;

use common::*;
use featherpost::db;
use featherpost::jobs::maintenance::{DataDirs, Schedule, run};

/// A fixed "now"; no test reads the wall clock.
fn base() -> jiff::Timestamp {
    jiff::Timestamp::from_second(1_796_000_000).unwrap()
}

fn later(hours: i64) -> jiff::Timestamp {
    base() + jiff::SignedDuration::from_hours(hours)
}

/// Insert a session for a fresh admin, with the given expiry and last use.
async fn session(app: &TestApp, id: &str, expires: jiff::Timestamp, seen: jiff::Timestamp) {
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sessions (id, user_id, created_at, last_seen_at, expires_at) \
         VALUES (?, (SELECT id FROM users LIMIT 1), ?, ?, ?)",
    )
    .bind(id)
    .bind(db::timestamp(seen))
    .bind(db::timestamp(seen))
    .bind(db::timestamp(expires))
    .execute(&app.db.write)
    .await
    .unwrap();
}

fn dirs(app: &TestApp) -> DataDirs {
    app.state.data_dirs()
}

async fn session_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

#[tokio::test]
async fn maintenance_removes_expired_sessions() {
    let app = app_with(&[]).await;
    let one_s = jiff::SignedDuration::from_secs(1);
    session(&app, "old", base() - one_s, base()).await;
    let report = run(&app.db, &dirs(&app), base(), &mut Schedule::default()).await;
    assert_eq!(report.sessions_removed, 1);
    assert_eq!(session_count(&app).await, 0);
}

#[tokio::test]
async fn maintenance_keeps_live_sessions() {
    let app = app_with(&[]).await;
    let one_s = jiff::SignedDuration::from_secs(1);
    session(&app, "live", base() + one_s, base()).await;
    let report = run(&app.db, &dirs(&app), base(), &mut Schedule::default()).await;
    assert_eq!(report.sessions_removed, 0);
    assert_eq!(session_count(&app).await, 1);
}

#[tokio::test]
async fn maintenance_removes_idle_sessions() {
    let app = app_with(&[]).await;
    session(&app, "idle", later(24 * 30), later(-24 * 7)).await;
    let report = run(&app.db, &dirs(&app), base(), &mut Schedule::default()).await;
    assert_eq!(report.sessions_removed, 1);
}

#[tokio::test]
async fn daily_and_weekly_steps_run_on_schedule() {
    let app = app_with(&[]).await;
    let mut schedule = Schedule::default();

    let first = run(&app.db, &dirs(&app), base(), &mut schedule).await;
    assert!(first.checkpointed && first.optimized);
    assert_eq!(first.integrity_ok, Some(true));
    assert_eq!(first.failures, 0);

    let hour = run(&app.db, &dirs(&app), later(1), &mut schedule).await;
    assert!(hour.checkpointed && !hour.optimized);
    assert_eq!(hour.integrity_ok, None);

    let day = run(&app.db, &dirs(&app), later(25), &mut schedule).await;
    assert!(day.optimized);
    assert_eq!(day.integrity_ok, None);

    let week = run(&app.db, &dirs(&app), later(24 * 8), &mut schedule).await;
    assert_eq!(week.integrity_ok, Some(true));
}

#[tokio::test]
async fn maintenance_step_failure_does_not_stop_the_run() {
    let app = app_with(&[]).await;
    app.db.write.close().await;
    let report = run(&app.db, &dirs(&app), base(), &mut Schedule::default()).await;
    // The session, notification, account-link, backup-run, audit and
    // referrer purges, checkpoint and optimize need the write pool; the integrity
    // check reads, so it still ran.
    assert_eq!(report.failures, 8, "{report:?}");
    assert!(report.integrity_ok.is_some());
}

#[tokio::test]
async fn failed_steps_are_not_marked_done() {
    let app = app_with(&[]).await;
    app.db.write.close().await;
    let mut schedule = Schedule::default();
    run(&app.db, &dirs(&app), base(), &mut schedule).await;
    // The failed optimize is retried next hour; the integrity check that ran
    // is not.
    assert_eq!(schedule.last_daily, None);
    assert_eq!(schedule.last_weekly, Some(base()));
}

async fn finishes(handle: tokio::task::JoinHandle<()>) -> bool {
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .is_ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_stops_on_signal() {
    let app = app_with(&[]).await;
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle =
        featherpost::jobs::maintenance::spawn(app.db.clone(), dirs(&app), app.state.clone(), rx);
    tx.send(true).unwrap();
    assert!(finishes(handle).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_stops_when_sender_dropped() {
    let app = app_with(&[]).await;
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle =
        featherpost::jobs::maintenance::spawn(app.db.clone(), dirs(&app), app.state.clone(), rx);
    drop(tx);
    assert!(finishes(handle).await);
}

/// Make a folder look `age` old to the sweep run at `base()`.
fn aged_dir(path: &std::path::Path, age: std::time::Duration) {
    std::fs::create_dir_all(path.join("files")).unwrap();
    std::fs::write(path.join("files/a.txt"), b"x").unwrap();
    let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_796_000_000);
    let mtime = base - age;
    std::fs::File::open(path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

#[tokio::test]
async fn maintenance_removes_old_temp_folders() {
    let app = app_with(&[]).await;
    let data = &app.state.cfg.data_dir;
    // `DATA_DIR/tmp` is made at startup.
    assert!(data.join("tmp").is_dir());
    let hours = |n: u64| std::time::Duration::from_secs(n * 3600);
    let old = ["pages", "themes", "media", "tmp"].map(|dir| data.join(dir).join(".tmp-x"));
    for dir in &old {
        aged_dir(dir, hours(2));
    }
    let fresh = data.join("pages/.tmp-fresh");
    aged_dir(&fresh, std::time::Duration::from_secs(30 * 60));

    let report = run(&app.db, &dirs(&app), base(), &mut Schedule::default()).await;
    assert_eq!(report.temp_removed, 4, "{report:?}");
    for dir in &old {
        assert!(!dir.exists(), "{}", dir.display());
    }
    assert!(fresh.join("files/a.txt").exists());
    assert_eq!(report.failures, 0);
}

#[tokio::test]
async fn maintenance_removes_expired_import_sessions() {
    let app = app_with(&[]).await;
    let tmp = app.state.cfg.data_dir.join("tmp");
    let session = |id: &str, created: jiff::Timestamp| {
        let dir = tmp.join(format!("import-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        let meta = serde_json::json!({
            "owner": 1, "created_at": created.to_string(), "state": "open",
        });
        std::fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
        dir
    };
    let old = session("0123456789abcdef0123456789abcdef", later(-25));
    let fresh = session("fedcba9876543210fedcba9876543210", later(-23));

    let report = run(&app.db, &dirs(&app), base(), &mut Schedule::default()).await;
    assert_eq!(report.imports_removed, 1, "{report:?}");
    assert!(!old.exists());
    assert!(fresh.join("meta.json").exists());
    assert_eq!(report.failures, 0);
}

#[tokio::test]
async fn a_damaged_database_raises_a_critical_notice() {
    use featherpost::jobs::maintenance::{Report, alert};
    let app = app_with(&[]).await;
    let kinds = || async {
        sqlx::query_as::<_, (String, String)>("SELECT kind, severity FROM notifications")
            .fetch_all(&app.db.read)
            .await
            .unwrap()
    };
    let healthy = Report {
        integrity_ok: Some(true),
        ..Report::default()
    };
    alert(&app.state.notify_parts(), &healthy).await.unwrap();
    alert(&app.state.notify_parts(), &Report::default())
        .await
        .unwrap();
    assert!(kinds().await.is_empty());

    let damaged = Report {
        integrity_ok: Some(false),
        ..Report::default()
    };
    alert(&app.state.notify_parts(), &damaged).await.unwrap();
    assert_eq!(
        kinds().await,
        [("db.integrity_failed".to_string(), "critical".to_string())]
    );
}

#[tokio::test]
async fn old_audit_rows_are_removed_daily() {
    let app = app_with(&[]).await;
    let at = |days: i64| {
        featherpost::db::timestamp(base() - jiff::SignedDuration::from_hours(24 * days))
    };
    for (action, days) in [
        ("auth.login_failed", 10),
        ("auth.login_failed", 100),
        ("user.invited", 180),
        ("user.invited", 190),
    ] {
        sqlx::query("INSERT INTO audit_log (action, created_at) VALUES (?, ?)")
            .bind(action)
            .bind(at(days))
            .execute(&app.db.write)
            .await
            .unwrap();
    }
    let report = run(&app.db, &dirs(&app), base(), &mut Schedule::default()).await;
    assert_eq!(report.audit_removed, 2, "{report:?}");
    let left: Vec<(String, String)> =
        sqlx::query_as("SELECT action, created_at FROM audit_log ORDER BY created_at DESC")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(
        left,
        [
            ("auth.login_failed".to_string(), at(10)),
            ("user.invited".to_string(), at(180))
        ]
    );
}

#[tokio::test]
async fn old_referrers_are_removed_daily() {
    let app = app_with(&[]).await;
    let day = |back: i64| {
        let at = base() - jiff::SignedDuration::from_hours(24 * back);
        at.strftime("%Y-%m-%d").to_string()
    };
    for back in [0, 400, 401] {
        sqlx::query("INSERT INTO referrer_views (day, host, views) VALUES (?, 'a.example', 1)")
            .bind(day(back))
            .execute(&app.db.write)
            .await
            .unwrap();
    }
    let report = run(&app.db, &dirs(&app), base(), &mut Schedule::default()).await;
    assert_eq!(report.referrers_removed, 1, "{report:?}");
    let left: Vec<String> = sqlx::query_scalar("SELECT day FROM referrer_views ORDER BY day DESC")
        .fetch_all(&app.db.read)
        .await
        .unwrap();
    assert_eq!(left, [day(0), day(400)]);
}
