//! The maintenance job: session purge, checkpoint, daily and weekly steps.

mod common;

use common::*;
use featherpost::db;
use featherpost::jobs::maintenance::{Schedule, run};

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
    let report = run(&app.db, base(), &mut Schedule::default()).await;
    assert_eq!(report.sessions_removed, 1);
    assert_eq!(session_count(&app).await, 0);
}

#[tokio::test]
async fn maintenance_keeps_live_sessions() {
    let app = app_with(&[]).await;
    let one_s = jiff::SignedDuration::from_secs(1);
    session(&app, "live", base() + one_s, base()).await;
    let report = run(&app.db, base(), &mut Schedule::default()).await;
    assert_eq!(report.sessions_removed, 0);
    assert_eq!(session_count(&app).await, 1);
}

#[tokio::test]
async fn maintenance_removes_idle_sessions() {
    let app = app_with(&[]).await;
    session(&app, "idle", later(24 * 30), later(-24 * 7)).await;
    let report = run(&app.db, base(), &mut Schedule::default()).await;
    assert_eq!(report.sessions_removed, 1);
}

#[tokio::test]
async fn daily_and_weekly_steps_run_on_schedule() {
    let app = app_with(&[]).await;
    let mut schedule = Schedule::default();

    let first = run(&app.db, base(), &mut schedule).await;
    assert!(first.checkpointed && first.optimized);
    assert_eq!(first.integrity_ok, Some(true));
    assert_eq!(first.failures, 0);

    let hour = run(&app.db, later(1), &mut schedule).await;
    assert!(hour.checkpointed && !hour.optimized);
    assert_eq!(hour.integrity_ok, None);

    let day = run(&app.db, later(25), &mut schedule).await;
    assert!(day.optimized);
    assert_eq!(day.integrity_ok, None);

    let week = run(&app.db, later(24 * 8), &mut schedule).await;
    assert_eq!(week.integrity_ok, Some(true));
}

#[tokio::test]
async fn maintenance_step_failure_does_not_stop_the_run() {
    let app = app_with(&[]).await;
    app.db.write.close().await;
    let report = run(&app.db, base(), &mut Schedule::default()).await;
    // Purge, checkpoint and optimize need the write pool; the integrity check
    // reads, so it still ran.
    assert_eq!(report.failures, 3, "{report:?}");
    assert!(report.integrity_ok.is_some());
}

#[tokio::test]
async fn failed_steps_are_not_marked_done() {
    let app = app_with(&[]).await;
    app.db.write.close().await;
    let mut schedule = Schedule::default();
    run(&app.db, base(), &mut schedule).await;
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
    let handle = featherpost::jobs::maintenance::spawn(app.db.clone(), rx);
    tx.send(true).unwrap();
    assert!(finishes(handle).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_stops_when_sender_dropped() {
    let app = app_with(&[]).await;
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle = featherpost::jobs::maintenance::spawn(app.db.clone(), rx);
    drop(tx);
    assert!(finishes(handle).await);
}
