//! The `user_identities` table: uniqueness, cascade, and the backup counter.

mod common;

use common::*;
use featherpost::repo::{user_identities as identities, users};

async fn seq(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT seq FROM content_version WHERE id = 1")
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

#[tokio::test]
async fn insert_and_find_both_ways() {
    let app = app_with(&[]).await;
    let uid = users::insert(&app.db.write, "lan", "Lan", None)
        .await
        .unwrap();
    let id = identities::insert(&app.db.write, uid, "google", "sub-1", "lan@gmail.com")
        .await
        .unwrap();
    let by_sub = identities::find_by_subject(&app.db.read, "google", "sub-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((by_sub.id, by_sub.user_id), (id, uid));
    assert_eq!(by_sub.email, "lan@gmail.com");
    assert!(by_sub.last_login_at.is_none());
    let by_user = identities::find_for_user(&app.db.read, uid, "google")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_user.subject, "sub-1");
    assert!(
        identities::find_by_subject(&app.db.read, "google", "other")
            .await
            .unwrap()
            .is_none()
    );
    let emails = identities::emails_for_users(&app.db.read).await.unwrap();
    assert_eq!(emails.get(&uid).map(String::as_str), Some("lan@gmail.com"));
}

#[tokio::test]
async fn a_subject_and_an_account_link_only_once() {
    let app = app_with(&[]).await;
    let a = users::insert(&app.db.write, "a", "A", None).await.unwrap();
    let b = users::insert(&app.db.write, "b", "B", None).await.unwrap();
    identities::insert(&app.db.write, a, "google", "sub-1", "a@gmail.com")
        .await
        .unwrap();
    // Same subject for another account.
    assert!(
        identities::insert(&app.db.write, b, "google", "sub-1", "b@gmail.com")
            .await
            .is_err()
    );
    // Second identity for the same account.
    assert!(
        identities::insert(&app.db.write, a, "google", "sub-2", "a2@gmail.com")
            .await
            .is_err()
    );
    // Unknown provider.
    assert!(
        identities::insert(&app.db.write, b, "github", "sub-3", "b@gmail.com")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn touch_login_is_not_a_content_change_but_link_and_unlink_are() {
    let app = app_with(&[]).await;
    let uid = users::insert(&app.db.write, "lan", "Lan", None)
        .await
        .unwrap();
    let before = seq(&app).await;
    let id = identities::insert(&app.db.write, uid, "google", "sub-1", "lan@gmail.com")
        .await
        .unwrap();
    let linked = seq(&app).await;
    assert!(linked > before);

    identities::touch_login(
        &app.db.write,
        id,
        "lan@gmail.com",
        "2026-12-13T00:00:00.000Z",
    )
    .await
    .unwrap();
    assert_eq!(seq(&app).await, linked);
    let row = identities::find_for_user(&app.db.read, uid, "google")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.last_login_at.as_deref(),
        Some("2026-12-13T00:00:00.000Z")
    );

    assert!(
        identities::delete_for_user(&app.db.write, uid, "google")
            .await
            .unwrap()
    );
    assert!(seq(&app).await > linked);
    assert!(
        !identities::delete_for_user(&app.db.write, uid, "google")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn deleting_the_user_removes_the_identity() {
    let app = app_with(&[]).await;
    let uid = users::insert(&app.db.write, "lan", "Lan", None)
        .await
        .unwrap();
    identities::insert(&app.db.write, uid, "google", "sub-1", "lan@gmail.com")
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(uid)
        .execute(&app.db.write)
        .await
        .unwrap();
    assert!(
        identities::find_by_subject(&app.db.read, "google", "sub-1")
            .await
            .unwrap()
            .is_none()
    );
}
