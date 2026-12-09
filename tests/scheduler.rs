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
    featherpost::services::users::create_or_reset_admin(&app.db, EMAIL, "Admin", PASSWORD)
        .await
        .unwrap();
    repo::users::find_by_email(&app.db.read, EMAIL)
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

    let count = tick(&app.db, &app.state.pages, minutes(2)).await.unwrap();

    assert_eq!(count, 1);
    assert_eq!(status(&app, due).await, "published");
    assert_eq!(status(&app, later).await, "scheduled");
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

    tick(&app.db, &app.state.pages, minutes(2)).await.unwrap();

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

    let count = tick(&app.db, &app.state.pages, minutes(2)).await.unwrap();

    assert_eq!(count, 0);
    assert_eq!(app.state.pages.bytes(), cached);
}
