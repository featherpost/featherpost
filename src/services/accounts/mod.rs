//! Several accounts: invite and reset links, roles, locks.
//!
//! Links carry a random token; only its SHA-256 is stored, and a link that
//! is unknown, used, revoked or expired is `NotFound` whichever it is.
//! Every change writes its audit row in the same transaction. Changes that
//! read the number of active administrators take SQLite's write lock first
//! ([`Db::begin_immediate`]), so two concurrent demotions cannot both pass.

mod invites;
mod links;
mod members;
#[cfg(test)]
mod testing;

use jiff::SignedDuration;
use serde_json::Value;
use sqlx::SqliteExecutor;

#[cfg(doc)]
use crate::db::Db;
use crate::repo::{self, users::User};
use crate::services::ServiceError;
use crate::services::auth::Tx;

/// What the first-time setup after Google needs, defined beside its signed
/// cookie.
pub use crate::security::preview::InviteSetup;

pub use invites::{
    accept_invite, check_invite_google, invite, open_invite_by_id, renew_invite, revoke_invite,
    suggest_username,
};
pub use links::{
    LinkKind, NewLink, OpenLink, create_reset_link, open_link, purge_links, reset_password,
    send_link_email,
};
pub(super) use members::still_admin;
pub use members::{
    Member, Members, PendingInvite, PersonFacts, PostAuthor, change_role, list, lock,
    pending_invite_count, person_facts, post_authors, sign_out_everywhere, unlock,
};

/// How long an invite link works.
pub const INVITE_TTL: SignedDuration = SignedDuration::from_hours(48);
/// How long a password reset link works.
pub const RESET_TTL: SignedDuration = SignedDuration::from_hours(1);
/// Used, revoked or expired links older than this are deleted.
pub const LINK_KEEP: SignedDuration = SignedDuration::from_hours(24 * 90);

/// The provider name of Google identities.
const GOOGLE: &str = "google";

async fn commit(tx: Tx) -> Result<(), ServiceError> {
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// The account `user_id`, or `NotFound`.
async fn target(conn: impl SqliteExecutor<'_>, user_id: i64) -> Result<User, ServiceError> {
    repo::users::find_by_id(conn, user_id)
        .await?
        .ok_or(ServiceError::NotFound)
}

async fn audit(
    conn: impl SqliteExecutor<'_>,
    actor: i64,
    action: &str,
    target: impl ToString,
    detail: &Value,
) -> Result<(), ServiceError> {
    let target = target.to_string();
    repo::audit::insert(conn, Some(actor), action, Some(&target), detail).await?;
    Ok(())
}
