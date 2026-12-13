//! Signing in with a linked Google account, and linking or unlinking one.
//! A Google account is matched by its `sub` only, never by email.

use jiff::Timestamp;
use serde_json::json;

use crate::db::{self, Db};
use crate::repo::{
    self,
    user_identities::{self as identities, Identity},
    users::User,
};
use crate::services::auth::{self, NewSession};
use crate::services::google::IdClaims;
use crate::services::{ServiceError, access, accounts, notifications};

const PROVIDER: &str = "google";

/// Sign in the account linked to the Google account in `claims`, replacing
/// `old_token`'s session. `Conflict("google_unlinked")` when no account is
/// linked to it, `Conflict("disabled")` when the account is locked. Failures
/// are audited without the stranger's email.
pub async fn sign_in(
    db: &Db,
    claims: &IdClaims,
    old_token: Option<&str>,
    now: Timestamp,
) -> Result<NewSession, ServiceError> {
    let mut tx = db.begin_immediate().await?;
    let identity = identities::find_by_subject(&mut *tx, PROVIDER, &claims.sub).await?;
    let user = match &identity {
        Some(i) => repo::users::find_by_id(&mut *tx, i.user_id).await?,
        None => None,
    };
    let (Some(identity), Some(user)) = (identity, user) else {
        return refuse(tx, None, "unlinked", "google_unlinked").await;
    };
    if user.disabled_at.is_some() {
        return refuse(tx, Some(user.id), "disabled", "disabled").await;
    }
    let session = auth::start_session(&mut tx, user.id, old_token, now).await?;
    identities::touch_login(&mut *tx, identity.id, &claims.email, &db::timestamp(now)).await?;
    repo::audit::insert(
        &mut *tx,
        Some(user.id),
        "auth.login_succeeded",
        None,
        &json!({ "method": "google" }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(session)
}

/// Audit a refused Google sign-in (committing the audit row) and return the
/// conflict `code`.
async fn refuse(
    mut tx: auth::Tx,
    user_id: Option<i64>,
    reason: &str,
    code: &'static str,
) -> Result<NewSession, ServiceError> {
    let detail = json!({ "method": "google", "reason": reason });
    repo::audit::insert(&mut *tx, user_id, "auth.login_failed", None, &detail).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Err(ServiceError::Conflict(code))
}

/// Audit a Google flow that was refused after Google answered, for
/// `purpose` (`"invite"` or `"link"`) with the conflict `reason`: action
/// `auth.login_failed`, the signed-in account's id when there is one, never
/// an email.
pub async fn audit_refusal(
    conn: impl sqlx::SqliteExecutor<'_>,
    user_id: Option<i64>,
    purpose: &str,
    reason: &str,
) -> Result<(), ServiceError> {
    let detail = json!({ "method": "google", "purpose": purpose, "reason": reason });
    repo::audit::insert(conn, user_id, "auth.login_failed", None, &detail).await?;
    Ok(())
}

/// Link the Google account in `claims` to `actor`'s account.
/// `Conflict("google_taken")` when it belongs to another account,
/// `Conflict("google_already_linked")` when `actor` has one already; both
/// are audited.
pub async fn link(
    db: &Db,
    actor: &User,
    claims: &IdClaims,
    _now: Timestamp,
) -> Result<(), ServiceError> {
    let mut tx = db.begin_immediate().await?;
    let refusal = match identities::find_by_subject(&mut *tx, PROVIDER, &claims.sub).await? {
        Some(other) if other.user_id == actor.id => Some("google_already_linked"),
        Some(_) => Some("google_taken"),
        None => identities::find_for_user(&mut *tx, actor.id, PROVIDER)
            .await?
            .map(|_| "google_already_linked"),
    };
    if let Some(code) = refusal {
        audit_refusal(&mut *tx, Some(actor.id), "link", code).await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        return Err(ServiceError::Conflict(code));
    }
    identities::insert(&mut *tx, actor.id, PROVIDER, &claims.sub, &claims.email).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "user.google_linked",
        None,
        &json!({}),
    )
    .await?;
    // A Google link signs in without the password and outlives a password
    // change: administrators (and the account itself) hear of each new one.
    let params = json!({ "email": claims.email, "username": actor.username });
    let none = notifications::Channels::default();
    let warning = notifications::Severity::Warning;
    notifications::raise(&mut tx, LINKED_KIND, warning, &params, None, false, &none).await?;
    if access::require_admin(actor).is_err() {
        notifications::raise(
            &mut tx,
            LINKED_KIND,
            warning,
            &params,
            Some(actor.id),
            false,
            &none,
        )
        .await?;
    }
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// The notification raised when a Google account is linked.
pub const LINKED_KIND: &str = "account.google_linked";

/// Remove `actor`'s own Google link; their sessions stay. `NotFound` when
/// nothing is linked.
pub async fn unlink(db: &Db, actor: &User, _now: Timestamp) -> Result<(), ServiceError> {
    let mut tx = db.begin_immediate().await?;
    if !identities::delete_for_user(&mut *tx, actor.id, PROVIDER).await? {
        return Err(ServiceError::NotFound);
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "user.google_unlinked",
        None,
        &json!({}),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// An administrator removes someone's Google link and signs that person out
/// everywhere. Works on a locked account. `NotFound` for non-administrators,
/// unknown accounts and accounts without a link; `Conflict("self")` for the
/// administrator's own account (Settings unlinks that one).
pub async fn admin_unlink(
    db: &Db,
    actor: &User,
    user_id: i64,
    _now: Timestamp,
) -> Result<(), ServiceError> {
    access::require_admin(actor)?;
    if user_id == actor.id {
        return Err(ServiceError::Conflict("self"));
    }
    let mut tx = db.begin_immediate().await?;
    accounts::still_admin(&mut *tx, actor).await?;
    if !identities::delete_for_user(&mut *tx, user_id, PROVIDER).await? {
        return Err(ServiceError::NotFound);
    }
    repo::sessions::delete_for_user_except(&mut *tx, user_id, None).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "user.google_unlinked",
        Some(&user_id.to_string()),
        &json!({ "by_admin": true }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// The Google account linked to `user_id`, if any.
pub async fn identity_of(db: &Db, user_id: i64) -> Result<Option<Identity>, ServiceError> {
    Ok(identities::find_for_user(&db.read, user_id, PROVIDER).await?)
}
