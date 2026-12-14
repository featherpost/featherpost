//! Invites bound to an email address, accepted only with the Google account
//! of that address: the invite, the check after Google, the first-time
//! setup and the signed setup cookie.

mod common;

use common::*;
use featherpost::repo::{account_links, user_identities as identities, users};
use featherpost::security::oauth_state;
use featherpost::security::permissions::Role;
use featherpost::services::ServiceError;
use featherpost::services::accounts::{self, InviteSetup};
use featherpost::services::google::IdClaims;
use featherpost::services::users::User;
use jiff::Timestamp;

const KEY: [u8; 32] = [9; 32];

fn claims(sub: &str, email: &str) -> IdClaims {
    IdClaims {
        sub: sub.into(),
        email: email.into(),
        name: Some("Lan Anh".into()),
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

async fn user_count(app: &TestApp) -> i64 {
    users::count(&app.db.read).await.unwrap()
}

fn is_conflict<T>(result: &Result<T, ServiceError>, code: &str) -> bool {
    matches!(result, Err(ServiceError::Conflict(c)) if *c == code)
}

fn is_invalid<T>(result: &Result<T, ServiceError>, key: &str) -> bool {
    matches!(result, Err(ServiceError::InvalidInput(k)) if *k == key)
}

/// An invite made before invites carried an email (no `email` column value).
async fn old_invite(app: &TestApp, admin: &User, now: Timestamp) -> i64 {
    let expires = featherpost::db::timestamp(now + accounts::INVITE_TTL);
    account_links::insert(
        &app.db.write,
        "invite",
        &"ab".repeat(32),
        None,
        Some("Old"),
        Some("author"),
        Some(admin.id),
        &expires,
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn invite_stores_the_email_trimmed_and_lower_cased() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let link = accounts::invite(&app.db, &admin, "Lan@Gmail.com ", Role::Editor, now)
        .await
        .unwrap();
    let row = account_links::find_by_id(&app.db.read, link.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.email.as_deref(), Some("lan@gmail.com"));
    assert_eq!(row.display_name, None);
    let pending = accounts::list(&app.db, &admin, now).await.unwrap().invites;
    assert_eq!(pending[0].email.as_deref(), Some("lan@gmail.com"));
    // The audit row does not carry the address.
    let details: Vec<String> = sqlx::query_scalar("SELECT detail FROM audit_log")
        .fetch_all(&app.db.read)
        .await
        .unwrap();
    assert!(details.iter().all(|d| !d.contains("lan@")), "{details:?}");
}

#[tokio::test]
async fn invite_refuses_bad_taken_and_pending_addresses() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let long = format!("{}@gmail.com", "a".repeat(250));
    for bad in ["", "lan", "@gmail.com", "lan@", "a@b@c", long.as_str()] {
        let result = accounts::invite(&app.db, &admin, bad, Role::Author, now).await;
        assert!(is_invalid(&result, "error.invite_email"), "{bad}");
    }
    accounts::invite(&app.db, &admin, "lan@gmail.com", Role::Author, now)
        .await
        .unwrap();
    let again = accounts::invite(&app.db, &admin, "LAN@gmail.com", Role::Editor, now).await;
    assert!(is_invalid(&again, "error.invite_email_pending"));

    let minh = account(&app, "minh", "author").await;
    identities::insert(
        &app.db.write,
        minh.id,
        "google",
        "sub-minh",
        "minh@gmail.com",
    )
    .await
    .unwrap();
    let taken = accounts::invite(&app.db, &admin, "Minh@Gmail.com", Role::Author, now).await;
    assert!(is_invalid(&taken, "error.invite_email_has_account"));
}

#[tokio::test]
async fn check_after_google_matches_the_email_case_insensitively() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let link = accounts::invite(&app.db, &admin, "lan@gmail.com", Role::Editor, now)
        .await
        .unwrap();
    let setup =
        accounts::check_invite_google(&app.db, link.id, &claims("s1", "LAN@gmail.com"), now)
            .await
            .unwrap();
    assert_eq!(setup.link_id, link.id);
    assert_eq!(setup.subject, "s1");
    assert_eq!(setup.email, "lan@gmail.com");
    assert_eq!(setup.name.as_deref(), Some("Lan Anh"));
    assert!(setup.expires_at > now.as_second());
    assert!(setup.expires_at <= now.as_second() + 600);
    // Nothing written.
    assert_eq!(user_count(&app).await, 1);
    assert!(
        identities::find_by_subject(&app.db.read, "google", "s1")
            .await
            .unwrap()
            .is_none()
    );

    let wrong =
        accounts::check_invite_google(&app.db, link.id, &claims("s2", "khac@gmail.com"), now).await;
    assert!(is_conflict(&wrong, "google_wrong_account"));

    let minh = account(&app, "minh", "author").await;
    identities::insert(&app.db.write, minh.id, "google", "s3", "old@gmail.com")
        .await
        .unwrap();
    let taken =
        accounts::check_invite_google(&app.db, link.id, &claims("s3", "lan@gmail.com"), now).await;
    assert!(is_conflict(&taken, "google_taken"));

    let unknown =
        accounts::check_invite_google(&app.db, 9999, &claims("s1", "lan@gmail.com"), now).await;
    assert!(matches!(unknown, Err(ServiceError::NotFound)));
    let late = now + accounts::INVITE_TTL;
    let expired =
        accounts::check_invite_google(&app.db, link.id, &claims("s1", "lan@gmail.com"), late).await;
    assert!(matches!(expired, Err(ServiceError::NotFound)));
}

#[tokio::test]
async fn old_invites_without_an_email_cannot_be_used_or_renewed() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let id = old_invite(&app, &admin, now).await;
    let checked =
        accounts::check_invite_google(&app.db, id, &claims("s1", "lan@gmail.com"), now).await;
    assert!(is_conflict(&checked, "invite_old"));
    let renewed = accounts::renew_invite(&app.db, &admin, id, now).await;
    assert!(is_conflict(&renewed, "invite_old"));
    // Still listed, and still revocable.
    let pending = accounts::list(&app.db, &admin, now).await.unwrap().invites;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].email, None);
    accounts::revoke_invite(&app.db, &admin, id, now)
        .await
        .unwrap();
}

#[tokio::test]
async fn renewing_keeps_the_email() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let first = accounts::invite(&app.db, &admin, "lan@gmail.com", Role::Admin, now)
        .await
        .unwrap();
    let renewed = accounts::renew_invite(&app.db, &admin, first.id, now)
        .await
        .unwrap();
    let row = account_links::find_by_id(&app.db.read, renewed.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.email.as_deref(), Some("lan@gmail.com"));
    assert_eq!(row.role.as_deref(), Some("admin"));
}

async fn invited_setup(app: &TestApp, admin: &User, now: Timestamp) -> (i64, InviteSetup) {
    let link = accounts::invite(&app.db, admin, "lan@gmail.com", Role::Editor, now)
        .await
        .unwrap();
    let setup =
        accounts::check_invite_google(&app.db, link.id, &claims("s1", "lan@gmail.com"), now)
            .await
            .unwrap();
    (link.id, setup)
}

#[tokio::test]
async fn accepting_creates_the_account_with_a_password_and_the_identity() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let (link_id, setup) = invited_setup(&app, &admin, now).await;

    let mismatch = accounts::accept_invite(
        &app.db,
        &setup,
        "Lan",
        "lan",
        PASSWORD,
        "other words",
        None,
        now,
    )
    .await;
    assert!(matches!(mismatch, Err(ServiceError::PasswordMismatch)));
    let taken = accounts::accept_invite(
        &app.db, &setup, "Lan", "ROOT", PASSWORD, PASSWORD, None, now,
    )
    .await;
    assert!(is_invalid(&taken, "error.username_taken"));
    assert_eq!(user_count(&app).await, 1);

    let session = accounts::accept_invite(
        &app.db, &setup, "Lan Anh", "lan", PASSWORD, PASSWORD, None, now,
    )
    .await
    .unwrap();
    let user = users::find_by_id(&app.db.read, session.user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.username, "lan");
    assert_eq!(user.display_name, "Lan Anh");
    assert_eq!(user.role, "editor");
    assert!(user.password_hash.is_some());
    let identity = identities::find_for_user(&app.db.read, user.id, "google")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (identity.subject.as_str(), identity.email.as_str()),
        ("s1", "lan@gmail.com")
    );
    let link = account_links::find_by_id(&app.db.read, link_id)
        .await
        .unwrap()
        .unwrap();
    assert!(link.used_at.is_some());
    assert_eq!(link.user_id, Some(user.id));
    let joined: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'user.joined'")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(joined.len(), 1);
    let detail: serde_json::Value = serde_json::from_str(&joined[0]).unwrap();
    assert_eq!(detail["role"], "editor");
    assert_eq!(detail["invited_by"], admin.id);
    assert_eq!(detail["method"], "google");
    assert!(!joined[0].contains("lan@"), "{joined:?}");
    let current = featherpost::services::auth::current_user(&app.db, &session.token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.id, user.id);
}

#[tokio::test]
async fn the_same_setup_is_accepted_once() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let (_, setup) = invited_setup(&app, &admin, now).await;
    let first =
        accounts::accept_invite(&app.db, &setup, "Lan", "lan", PASSWORD, PASSWORD, None, now).await;
    assert!(first.is_ok());
    let second = accounts::accept_invite(
        &app.db, &setup, "Lan", "lan2", PASSWORD, PASSWORD, None, now,
    )
    .await;
    assert!(matches!(second, Err(ServiceError::NotFound)));
    assert_eq!(user_count(&app).await, 2);
}

#[tokio::test]
async fn a_setup_whose_invite_was_revoked_is_refused() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let (link_id, setup) = invited_setup(&app, &admin, now).await;
    accounts::revoke_invite(&app.db, &admin, link_id, now)
        .await
        .unwrap();
    let result =
        accounts::accept_invite(&app.db, &setup, "Lan", "lan", PASSWORD, PASSWORD, None, now).await;
    assert!(matches!(result, Err(ServiceError::NotFound)));
    assert_eq!(user_count(&app).await, 1);
}

#[tokio::test]
async fn a_google_account_linked_meanwhile_is_refused_at_submit() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let (link_id, setup) = invited_setup(&app, &admin, now).await;
    identities::insert(&app.db.write, admin.id, "google", "s1", "lan@gmail.com")
        .await
        .unwrap();
    let result =
        accounts::accept_invite(&app.db, &setup, "Lan", "lan", PASSWORD, PASSWORD, None, now).await;
    assert!(is_conflict(&result, "google_taken"));
    assert_eq!(user_count(&app).await, 1);
    // The invite stays live.
    let link = account_links::find_by_id(&app.db.read, link_id)
        .await
        .unwrap()
        .unwrap();
    assert!(link.used_at.is_none());
}

#[tokio::test]
async fn an_expired_setup_is_refused() {
    let app = app_with(&[]).await;
    let admin = account(&app, "root", "admin").await;
    let now = Timestamp::now();
    let (_, mut setup) = invited_setup(&app, &admin, now).await;
    setup.expires_at = now.as_second() - 1;
    let result =
        accounts::accept_invite(&app.db, &setup, "Lan", "lan", PASSWORD, PASSWORD, None, now).await;
    assert!(matches!(result, Err(ServiceError::NotFound)), "{result:?}");
    assert_eq!(user_count(&app).await, 1);
}

#[tokio::test]
async fn usernames_are_suggested_from_the_email() {
    let app = app_with(&[]).await;
    assert_eq!(
        accounts::suggest_username(&app.db, "lan@gmail.com")
            .await
            .unwrap(),
        "lan"
    );
    account(&app, "lan", "author").await;
    assert_eq!(
        accounts::suggest_username(&app.db, "lan@gmail.com")
            .await
            .unwrap(),
        "lan2"
    );
    account(&app, "lan2", "author").await;
    assert_eq!(
        accounts::suggest_username(&app.db, "Lan@gmail.com")
            .await
            .unwrap(),
        "lan3"
    );
    assert_eq!(
        accounts::suggest_username(&app.db, "a.b+x@gmail.com")
            .await
            .unwrap(),
        "a.bx"
    );
    assert_eq!(
        accounts::suggest_username(&app.db, "a@gmail.com")
            .await
            .unwrap(),
        "user"
    );
    assert_eq!(
        accounts::suggest_username(&app.db, "+@gmail.com")
            .await
            .unwrap(),
        "user"
    );
    account(&app, "user", "author").await;
    assert_eq!(
        accounts::suggest_username(&app.db, "ab@gmail.com")
            .await
            .unwrap(),
        "user2"
    );
}

#[tokio::test]
async fn setup_token_round_trips_and_rejects_tampering_and_expiry() {
    let now = 1_800_000_000;
    let setup = InviteSetup {
        link_id: 7,
        subject: "s1".into(),
        email: "lan@gmail.com".into(),
        name: Some("Lan Anh".into()),
        expires_at: now + 600,
    };
    let value = oauth_state::sign_invite_setup(&KEY, &setup);
    let back = oauth_state::verify_invite_setup(&KEY, &value, now).unwrap();
    assert_eq!(back, setup);
    // Expired, too far ahead, another key.
    assert_eq!(
        oauth_state::verify_invite_setup(&KEY, &value, now + 601),
        None
    );
    let far = InviteSetup {
        expires_at: now + 601,
        ..setup.clone()
    };
    let far = oauth_state::sign_invite_setup(&KEY, &far);
    assert_eq!(oauth_state::verify_invite_setup(&KEY, &far, now), None);
    assert_eq!(
        oauth_state::verify_invite_setup(&[8; 32], &value, now),
        None
    );
    // A changed payload with the old MAC.
    let (payload, mac) = value.rsplit_once('.').unwrap();
    let mut bytes = payload.as_bytes().to_vec();
    bytes[3] = if bytes[3] == b'A' { b'B' } else { b'A' };
    let forged = format!("{}.{mac}", String::from_utf8(bytes).unwrap());
    assert_eq!(oauth_state::verify_invite_setup(&KEY, &forged, now), None);
    // Other kinds of token are not setup tokens.
    let oauth = oauth_state::sign_oauth(&KEY, "state", "verifier", now + 60);
    assert_eq!(oauth_state::verify_invite_setup(&KEY, &oauth, now), None);
    for bad in ["", ".", "abc", "abc.def"] {
        assert_eq!(
            oauth_state::verify_invite_setup(&KEY, bad, now),
            None,
            "{bad}"
        );
    }
}
