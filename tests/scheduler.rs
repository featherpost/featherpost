//! The scheduler tick: publishes due posts and drops the page cache.

mod common;

use axum::http::StatusCode;
use common::*;
use featherpost::jobs::scheduler::tick;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

/// A fixed "now"; no test reads the wall clock.
fn base() -> jiff::Timestamp {
    jiff::Timestamp::from_second(1_796_000_000).unwrap()
}

fn minutes(n: i64) -> jiff::Timestamp {
    base() + jiff::SignedDuration::from_mins(n)
}

async fn admin(app: &TestApp) -> User {
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

/// A draft scheduled (from `base()`) to go live at `at`.
async fn scheduled(app: &TestApp, user: &User, title: &str, at: jiff::Timestamp) -> i64 {
    let content = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Body"}]}]}"#;
    let id = posts::create_with(
        &app.db,
        user,
        &Draft {
            title,
            summary: "",
            slug: None,
            content_json: content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::schedule(&app.db, user, id, at, base())
        .await
        .unwrap();
    id
}

async fn status(app: &TestApp, id: i64) -> String {
    repo::posts::find(&app.db.read, id)
        .await
        .unwrap()
        .unwrap()
        .status
}

#[tokio::test]
async fn tick_publishes_due_posts() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let due = scheduled(&app, &user, "Due", minutes(1)).await;
    let later = scheduled(&app, &user, "Later", minutes(3)).await;

    let count = tick(&app.db, &app.state.pages, minutes(2), &mut None)
        .await
        .unwrap();

    assert_eq!(count, 1);
    assert_eq!(status(&app, due).await, "published");
    assert_eq!(status(&app, later).await, "scheduled");
}

#[tokio::test]
async fn unreadable_site_settings_do_not_fail_a_tick_that_published() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let due = scheduled(&app, &user, "Due", minutes(1)).await;
    // A value that is not JSON makes the settings read fail.
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_title', 'not json')")
        .execute(&app.db.write)
        .await
        .unwrap();

    let count = tick(&app.db, &app.state.pages, minutes(2), &mut None)
        .await
        .unwrap();

    assert_eq!(count, 1);
    assert_eq!(status(&app, due).await, "published");
}

#[tokio::test]
async fn scheduler_publish_clears_cache() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    scheduled(&app, &user, "Scheduled Title", minutes(1)).await;

    let (code, _, body) = get(&app, "localhost", "/").await;
    assert_eq!(code, StatusCode::OK);
    assert!(!body.contains("Scheduled Title"));
    assert!(app.state.pages.bytes() > 0, "home page is cached");

    tick(&app.db, &app.state.pages, minutes(2), &mut None)
        .await
        .unwrap();

    assert_eq!(app.state.pages.bytes(), 0);
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains("Scheduled Title"));
}

#[tokio::test]
async fn tick_without_due_posts_keeps_cache() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    scheduled(&app, &user, "Later", minutes(5)).await;
    get(&app, "localhost", "/").await;
    let cached = app.state.pages.bytes();
    assert!(cached > 0);

    let count = tick(&app.db, &app.state.pages, minutes(2), &mut None)
        .await
        .unwrap();

    assert_eq!(count, 0);
    assert_eq!(app.state.pages.bytes(), cached);
}

fn at(rfc3339: &str) -> jiff::Timestamp {
    rfc3339.parse().unwrap()
}

#[tokio::test]
async fn new_year_in_the_site_zone_clears_the_cache() {
    let app = app_with(&[]).await;
    let mut year = None;
    let pages = &app.state.pages;

    tick(&app.db, pages, at("2026-12-31T23:58:00Z"), &mut year)
        .await
        .unwrap();
    assert_eq!(year, Some(2026));
    get(&app, "localhost", "/").await;
    let cached = pages.bytes();
    assert!(cached > 0);

    tick(&app.db, pages, at("2026-12-31T23:59:00Z"), &mut year)
        .await
        .unwrap();
    assert_eq!(pages.bytes(), cached, "same year keeps the cache");

    tick(&app.db, pages, at("2027-01-01T00:00:00Z"), &mut year)
        .await
        .unwrap();
    assert_eq!(pages.bytes(), 0);
    assert_eq!(year, Some(2027));

    // Cached again, a later tick in 2027 leaves it alone.
    get(&app, "localhost", "/").await;
    let cached = pages.bytes();
    tick(&app.db, pages, at("2027-01-01T00:01:00Z"), &mut year)
        .await
        .unwrap();
    assert_eq!(pages.bytes(), cached);
}

#[tokio::test]
async fn the_year_follows_the_site_time_zone() {
    let app = app_with(&[]).await;
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_timezone', ?)")
        .bind(r#""Asia/Ho_Chi_Minh""#)
        .execute(&app.db.write)
        .await
        .unwrap();
    let mut year = None;
    let pages = &app.state.pages;
    // 16:59 UTC is 23:59 on New Year's Eve in Ho Chi Minh City (UTC+7).
    tick(&app.db, pages, at("2026-12-31T16:59:00Z"), &mut year)
        .await
        .unwrap();
    assert_eq!(year, Some(2026));
    get(&app, "localhost", "/").await;
    assert!(pages.bytes() > 0);

    tick(&app.db, pages, at("2026-12-31T17:00:00Z"), &mut year)
        .await
        .unwrap();
    assert_eq!(year, Some(2027));
    assert_eq!(pages.bytes(), 0);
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
    let handle = featherpost::jobs::scheduler::spawn(app.db.clone(), app.state.pages.clone(), rx);
    tx.send(true).unwrap();
    assert!(finishes(handle).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_stops_when_sender_dropped() {
    let app = app_with(&[]).await;
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle = featherpost::jobs::scheduler::spawn(app.db.clone(), app.state.pages.clone(), rx);
    drop(tx);
    assert!(finishes(handle).await);
}
