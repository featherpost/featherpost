//! Shared by the account tests: accounts, sessions and audit rows in a
//! test database.

#![cfg(test)]

use jiff::Timestamp;

use crate::db::Db;
use crate::repo::{self, users::User};
use crate::security::tokens;
use crate::services::ServiceError;
use crate::services::auth;
use crate::services::google::IdClaims;

use super::{InviteSetup, check_invite_google};

pub(super) const PW: &str = "correct horse battery staple";
pub(super) const NEW_PW: &str = "another long passphrase";

pub(super) fn hours(n: i64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_hours(n)
}

pub(super) fn secs(n: i64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_secs(n)
}

pub(super) async fn reload(db: &Db, id: i64) -> User {
    repo::users::find_by_id(&db.read, id)
        .await
        .unwrap()
        .unwrap()
}

/// The first administrator, made by setup (with a password).
pub(super) async fn root(db: &Db) -> User {
    let s = auth::setup_admin(db, "root", "Root", PW, "Blog")
        .await
        .unwrap();
    reload(db, s.user_id).await
}

/// Another account with `role` (no usable password).
pub(super) async fn member(db: &Db, name: &str, role: &str) -> User {
    let id = repo::users::insert_with_role(&db.write, name, name, "x", role)
        .await
        .unwrap();
    reload(db, id).await
}

pub(super) async fn add_session(db: &Db, user_id: i64, tag: &str) {
    repo::sessions::insert(&db.write, &tokens::sha256_hex(tag), user_id)
        .await
        .unwrap();
}

pub(super) async fn sessions_of(db: &Db, user_id: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&db.read)
        .await
        .unwrap()
}

pub(super) async fn audit(db: &Db, action: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = ? ORDER BY id")
        .bind(action)
        .fetch_all(&db.read)
        .await
        .unwrap()
}

pub(super) fn is_conflict(result: &Result<(), ServiceError>, code: &str) -> bool {
    matches!(result, Err(ServiceError::Conflict(c)) if *c == code)
}

/// Step 1 of accepting invite `link_id` with a Google account of `email`.
pub(super) async fn setup_for(db: &Db, link_id: i64, email: &str, now: Timestamp) -> InviteSetup {
    let claims = IdClaims {
        sub: format!("sub-{link_id}"),
        email: email.to_string(),
        name: None,
    };
    check_invite_google(db, link_id, &claims, now)
        .await
        .unwrap()
}
