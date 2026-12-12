//! Google sign-in, link and unlink services.

mod common;

use common::*;
use featherpost::repo::{user_identities as identities, users};
use featherpost::services::ServiceError;
use featherpost::services::auth;
use featherpost::services::google::IdClaims;
use featherpost::services::google_accounts as google;
use featherpost::services::users::User;
use jiff::Timestamp;

fn claims(sub: &str, email: &str) -> IdClaims {
    IdClaims {
        sub: sub.into(),
        email: email.into(),
        name: None,
    }
}

async fn account(app: &TestApp, name: &str, role: &str) -> User {
    let hash = featherpost::security::passwords::hash(PASSWORD.to_string())
        .await
        .unwrap();
    let id = users::insert_with_role(&app.db.write, name, name, &hash, role)
        .await
        .unwrap();
    users::find_by_id(&app.db.read, id).await.unwrap().unwrap()
}

async fn seq(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT seq FROM content_version WHERE id = 1")
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

async fn sessions_of(app: &TestApp, user_id: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

async fn audit(app: &TestApp) -> Vec<(Option<i64>, String, String)> {
    sqlx::query_as("SELECT user_id, action, detail FROM audit_log ORDER BY id")
        .fetch_all(&app.db.read)
        .await
        .unwrap()
}

fn now() -> Timestamp {
    Timestamp::now()
}

#[tokio::test]
async fn unlinked_account_is_refused_without_a_trace_of_the_email() {
    let app = app_with(&[]).await;
    let err = google::sign_in(
        &app.db,
        &claims("nobody", "stranger@gmail.com"),
        None,
        now(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ServiceError::Conflict("google_unlinked")));
    let rows = audit(&app).await;
    assert_eq!(rows.len(), 1);
    let (user_id, action, detail) = &rows[0];
    assert_eq!((user_id, action.as_str()), (&None, "auth.login_failed"));
    assert!(detail.contains("unlinked") && detail.contains("google"));
    assert!(!detail.contains('@'));
}

#[tokio::test]
async fn email_never_matches_an_account() {
    let app = app_with(&[]).await;
    let user = account(&app, "lan@gmail.com", "author").await;
    let err = google::sign_in(&app.db, &claims("sub-x", "lan@gmail.com"), None, now())
        .await
        .unwrap_err();
    assert!(matches!(err, ServiceError::Conflict("google_unlinked")));
    assert_eq!(sessions_of(&app, user.id).await, 0);
}

#[tokio::test]
async fn locked_linked_user_is_refused() {
    let app = app_with(&[]).await;
    let user = account(&app, "lan", "author").await;
    identities::insert(&app.db.write, user.id, "google", "s1", "lan@gmail.com")
        .await
        .unwrap();
    users::set_disabled(&app.db.write, user.id, true)
        .await
        .unwrap();
    let err = google::sign_in(&app.db, &claims("s1", "lan@gmail.com"), None, now())
        .await
        .unwrap_err();
    assert!(matches!(err, ServiceError::Conflict("disabled")));
    assert_eq!(sessions_of(&app, user.id).await, 0);
    let rows = audit(&app).await;
    let last = rows.last().unwrap();
    assert_eq!(last.0, Some(user.id));
    assert_eq!(last.1, "auth.login_failed");
    assert!(last.2.contains("disabled") && !last.2.contains('@'));
}

#[tokio::test]
async fn linked_user_signs_in_and_the_email_is_refreshed() {
    let app = app_with(&[]).await;
    let user = account(&app, "lan", "author").await;
    let id = identities::insert(&app.db.write, user.id, "google", "s1", "old@gmail.com")
        .await
        .unwrap();
    let before = seq(&app).await;
    let session = google::sign_in(&app.db, &claims("s1", "new@gmail.com"), None, now())
        .await
        .unwrap();
    assert_eq!(session.user_id, user.id);
    assert!(
        auth::current_user(&app.db, &session.token)
            .await
            .unwrap()
            .is_some()
    );
    let identity = google::identity_of(&app.db, user.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(identity.id, id);
    assert_eq!(identity.email, "new@gmail.com");
    assert!(identity.last_login_at.is_some());
    let fresh = users::find_by_id(&app.db.read, user.id)
        .await
        .unwrap()
        .unwrap();
    assert!(fresh.last_login_at.is_some());
    let rows = audit(&app).await;
    let last = rows.last().unwrap();
    assert_eq!(last.1, "auth.login_succeeded");
    assert!(last.2.contains("google") && !last.2.contains('@'));
    // A changed address counts as a content change for backups.
    assert!(seq(&app).await > before);
}

#[tokio::test]
async fn an_unchanged_email_does_not_bump_the_backup_counter() {
    let app = app_with(&[]).await;
    let user = account(&app, "lan", "author").await;
    identities::insert(&app.db.write, user.id, "google", "s1", "same@gmail.com")
        .await
        .unwrap();
    let before = seq(&app).await;
    google::sign_in(&app.db, &claims("s1", "same@gmail.com"), None, now())
        .await
        .unwrap();
    // last_login_at on the user and on the identity are not content.
    assert_eq!(seq(&app).await, before);
}

#[tokio::test]
async fn sign_in_replaces_the_old_session() {
    let app = app_with(&[]).await;
    let user = account(&app, "lan", "author").await;
    identities::insert(&app.db.write, user.id, "google", "s1", "lan@gmail.com")
        .await
        .unwrap();
    let first = google::sign_in(&app.db, &claims("s1", "lan@gmail.com"), None, now())
        .await
        .unwrap();
    let second = google::sign_in(
        &app.db,
        &claims("s1", "lan@gmail.com"),
        Some(&first.token),
        now(),
    )
    .await
    .unwrap();
    assert!(
        auth::current_user(&app.db, &first.token)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth::current_user(&app.db, &second.token)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn password_sign_in_still_works() {
    let app = app_with(&[]).await;
    let user = account(&app, "lan@example.com", "author").await;
    let first = auth::sign_in(&app.db, "lan@example.com", PASSWORD, None)
        .await
        .unwrap();
    let second = auth::sign_in(&app.db, "lan@example.com", PASSWORD, Some(&first.token))
        .await
        .unwrap();
    assert_eq!(second.user_id, user.id);
    assert!(
        auth::current_user(&app.db, &first.token)
            .await
            .unwrap()
            .is_none()
    );
    let fresh = users::find_by_id(&app.db.read, user.id)
        .await
        .unwrap()
        .unwrap();
    assert!(fresh.last_login_at.is_some());
    assert!(
        audit(&app)
            .await
            .iter()
            .any(|r| r.1 == "auth.login_succeeded" && r.2 == "{}")
    );
}

#[tokio::test]
async fn link_twice_and_taken_subject() {
    let app = app_with(&[]).await;
    let a = account(&app, "a", "author").await;
    let b = account(&app, "b", "author").await;
    google::link(&app.db, &a, &claims("s1", "a@gmail.com"), now())
        .await
        .unwrap();
    assert_eq!(
        google::identity_of(&app.db, a.id)
            .await
            .unwrap()
            .unwrap()
            .email,
        "a@gmail.com"
    );
    let again = google::link(&app.db, &a, &claims("s2", "a2@gmail.com"), now()).await;
    assert!(matches!(
        again,
        Err(ServiceError::Conflict("google_already_linked"))
    ));
    let same = google::link(&app.db, &a, &claims("s1", "a@gmail.com"), now()).await;
    assert!(matches!(
        same,
        Err(ServiceError::Conflict("google_already_linked"))
    ));
    let taken = google::link(&app.db, &b, &claims("s1", "b@gmail.com"), now()).await;
    assert!(matches!(taken, Err(ServiceError::Conflict("google_taken"))));
    assert!(google::identity_of(&app.db, b.id).await.unwrap().is_none());
    let linked: Vec<_> = audit(&app)
        .await
        .into_iter()
        .filter(|r| r.1 == "user.google_linked")
        .collect();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].2, "{}");
}

#[tokio::test]
async fn unlink_keeps_sessions_and_needs_a_link() {
    let app = app_with(&[]).await;
    let a = account(&app, "a@example.com", "author").await;
    let none = google::unlink(&app.db, &a, now()).await;
    assert!(matches!(none, Err(ServiceError::NotFound)));
    google::link(&app.db, &a, &claims("s1", "a@gmail.com"), now())
        .await
        .unwrap();
    auth::sign_in(&app.db, "a@example.com", PASSWORD, None)
        .await
        .unwrap();
    google::unlink(&app.db, &a, now()).await.unwrap();
    assert!(google::identity_of(&app.db, a.id).await.unwrap().is_none());
    assert_eq!(sessions_of(&app, a.id).await, 1);
    assert!(
        audit(&app)
            .await
            .iter()
            .any(|r| r.1 == "user.google_unlinked" && r.2 == "{}")
    );
}

#[tokio::test]
async fn admin_unlink_is_for_admins_and_ends_sessions() {
    let app = app_with(&[]).await;
    let admin = account(&app, "boss", "admin").await;
    let editor = account(&app, "ed", "editor").await;
    let target = account(&app, "target@example.com", "author").await;
    google::link(&app.db, &target, &claims("s1", "t@gmail.com"), now())
        .await
        .unwrap();
    auth::sign_in(&app.db, "target@example.com", PASSWORD, None)
        .await
        .unwrap();
    assert_eq!(sessions_of(&app, target.id).await, 1);

    let denied = google::admin_unlink(&app.db, &editor, target.id, now()).await;
    assert!(matches!(denied, Err(ServiceError::NotFound)));
    assert!(
        google::identity_of(&app.db, target.id)
            .await
            .unwrap()
            .is_some()
    );

    // Works on a locked target.
    users::set_disabled(&app.db.write, target.id, true)
        .await
        .unwrap();
    google::admin_unlink(&app.db, &admin, target.id, now())
        .await
        .unwrap();
    assert!(
        google::identity_of(&app.db, target.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(sessions_of(&app, target.id).await, 0);
    let rows = audit(&app).await;
    let last = rows.last().unwrap();
    assert_eq!(
        (last.0, last.1.as_str()),
        (Some(admin.id), "user.google_unlinked")
    );
    assert!(last.2.contains("by_admin"));

    let again = google::admin_unlink(&app.db, &admin, target.id, now()).await;
    assert!(matches!(again, Err(ServiceError::NotFound)));
}

#[tokio::test]
async fn admin_unlink_refuses_the_own_account() {
    let app = app_with(&[]).await;
    let admin = account(&app, "boss", "admin").await;
    google::link(&app.db, &admin, &claims("s-boss", "boss@gmail.com"), now())
        .await
        .unwrap();
    let own = google::admin_unlink(&app.db, &admin, admin.id, now()).await;
    assert!(
        matches!(own, Err(ServiceError::Conflict("self"))),
        "{own:?}"
    );
    assert!(
        google::identity_of(&app.db, admin.id)
            .await
            .unwrap()
            .is_some()
    );
}
