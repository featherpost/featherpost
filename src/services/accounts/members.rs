//! The members list and what an administrator changes on an account:
//! role, lock, sessions; at least one active administrator is kept.

use jiff::Timestamp;
use serde_json::json;
use sqlx::SqliteExecutor;

use crate::db::{self, Db};
use crate::repo::{self, users::User};
use crate::security::permissions::{Perm, Role};
use crate::services::auth::Tx;
use crate::services::{ServiceError, access};

use super::{audit, commit, target};

/// One account on the members screen.
#[derive(Debug)]
pub struct Member {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: Role,
    /// Stored timestamp format, `None` before the first sign-in.
    pub last_login_at: Option<String>,
    pub locked: bool,
    /// The account of the person looking.
    pub is_self: bool,
    /// The only active administrator: its role and lock cannot change.
    pub is_last_admin: bool,
    /// The last seen address of the linked Google account, if any.
    pub google_email: Option<String>,
}

/// An invite that is unused, unrevoked and not expired. The link itself is
/// never shown again.
#[derive(Debug)]
pub struct PendingInvite {
    pub id: i64,
    /// The name of an invite made before invites carried an email.
    pub display_name: String,
    /// The address the invite is bound to (`None` for an old invite).
    pub email: Option<String>,
    pub role: Role,
    pub created_at: String,
    pub expires_at: String,
}

/// The members screen: every account, oldest first, and pending invites,
/// newest first.
#[derive(Debug)]
pub struct Members {
    pub people: Vec<Member>,
    pub invites: Vec<PendingInvite>,
}

/// `NotFound` unless `actor` is, as stored now, an active administrator
/// (a request made just before the actor was demoted or locked is refused).
pub(in crate::services) async fn still_admin(
    conn: impl SqliteExecutor<'_>,
    actor: &User,
) -> Result<(), ServiceError> {
    match repo::users::find_by_id(conn, actor.id).await? {
        Some(fresh) if fresh.disabled_at.is_none() => access::require_admin(&fresh),
        _ => Err(ServiceError::NotFound),
    }
}

/// The target of a change to someone else's account, read inside `tx`:
/// `NotFound` if missing, `Conflict("self")` for the actor's own account.
async fn other_account(tx: &mut Tx, actor: &User, user_id: i64) -> Result<User, ServiceError> {
    let user = target(&mut **tx, user_id).await?;
    if user.id == actor.id {
        return Err(ServiceError::Conflict("self"));
    }
    Ok(user)
}

/// `Conflict("last_admin")` when `user` is the only active administrator.
/// Read inside the write transaction, which holds the write lock.
async fn keep_one_admin(tx: &mut Tx, user: &User) -> Result<(), ServiceError> {
    let active_admin = Role::parse(&user.role) == Role::Admin && user.disabled_at.is_none();
    if active_admin && repo::users::count_active_admins(&mut **tx).await? <= 1 {
        return Err(ServiceError::Conflict("last_admin"));
    }
    Ok(())
}

/// Change someone else's role. Every session of theirs ends; demoting an
/// administrator also revokes the links they made. The last active
/// administrator cannot be demoted.
pub async fn change_role(
    db: &Db,
    actor: &User,
    user_id: i64,
    role: Role,
) -> Result<(), ServiceError> {
    access::require_admin(actor)?;
    let mut tx = db.begin_immediate().await?;
    let user = other_account(&mut tx, actor, user_id).await?;
    let from = Role::parse(&user.role);
    if from == Role::Admin && role != Role::Admin {
        keep_one_admin(&mut tx, &user).await?;
    }
    still_admin(&mut *tx, actor).await?;
    if user.role == role.code() {
        return Ok(());
    }
    repo::users::set_role(&mut *tx, user.id, role.code()).await?;
    repo::sessions::delete_for_user_except(&mut *tx, user.id, None).await?;
    let mut detail = json!({ "from": user.role, "to": role.code() });
    if from == Role::Admin {
        let now = db::timestamp(Timestamp::now());
        let revoked = repo::account_links::revoke_created_by(&mut *tx, user.id, &now).await?;
        detail["links_revoked"] = json!(revoked);
    }
    audit(&mut *tx, actor.id, "user.role_changed", user.id, &detail).await?;
    commit(tx).await
}

/// Lock someone else's account: it cannot sign in, every session ends,
/// and every unused link it made, or that resets its password, is revoked.
/// The last active administrator cannot be locked.
pub async fn lock(db: &Db, actor: &User, user_id: i64) -> Result<(), ServiceError> {
    access::require_admin(actor)?;
    let mut tx = db.begin_immediate().await?;
    let user = other_account(&mut tx, actor, user_id).await?;
    keep_one_admin(&mut tx, &user).await?;
    still_admin(&mut *tx, actor).await?;
    if user.disabled_at.is_some() {
        return Ok(());
    }
    repo::users::set_disabled(&mut *tx, user.id, true).await?;
    repo::sessions::delete_for_user_except(&mut *tx, user.id, None).await?;
    let now = db::timestamp(Timestamp::now());
    // One clock for both: the links of one lock share their revoke time.
    let revoked = repo::account_links::revoke_created_by(&mut *tx, user.id, &now).await?
        + repo::account_links::revoke_resets_for(&mut *tx, user.id, &now).await?;
    let detail = json!({ "links_revoked": revoked });
    audit(&mut *tx, actor.id, "user.disabled", user.id, &detail).await?;
    commit(tx).await
}

/// Unlock an account.
pub async fn unlock(db: &Db, actor: &User, user_id: i64) -> Result<(), ServiceError> {
    access::require_admin(actor)?;
    let mut tx = db.begin_immediate().await?;
    still_admin(&mut *tx, actor).await?;
    let user = target(&mut *tx, user_id).await?;
    if user.disabled_at.is_none() {
        return Ok(());
    }
    repo::users::set_disabled(&mut *tx, user.id, false).await?;
    audit(&mut *tx, actor.id, "user.enabled", user.id, &json!({})).await?;
    commit(tx).await
}

/// End every session of someone else's account.
pub async fn sign_out_everywhere(db: &Db, actor: &User, user_id: i64) -> Result<(), ServiceError> {
    access::require_admin(actor)?;
    let mut tx = db.begin_immediate().await?;
    let user = other_account(&mut tx, actor, user_id).await?;
    still_admin(&mut *tx, actor).await?;
    let count = repo::sessions::delete_for_user_except(&mut *tx, user.id, None).await?;
    let detail = json!({ "count": count });
    audit(
        &mut *tx,
        actor.id,
        "user.sessions_revoked",
        user.id,
        &detail,
    )
    .await?;
    commit(tx).await
}

/// The members screen (admins only), with invites pending at `now`.
pub async fn list(db: &Db, actor: &User, now: Timestamp) -> Result<Members, ServiceError> {
    access::require_admin(actor)?;
    let users = repo::users::list_all(&db.read).await?;
    let active_admin = |u: &User| Role::parse(&u.role) == Role::Admin && u.disabled_at.is_none();
    let admins = users.iter().filter(|u| active_admin(u)).count();
    let mut google = repo::user_identities::emails_for_users(&db.read).await?;
    let people = users
        .iter()
        .map(|u| Member {
            id: u.id,
            username: u.username.clone(),
            display_name: u.display_name.clone(),
            role: Role::parse(&u.role),
            last_login_at: u.last_login_at.clone(),
            locked: u.disabled_at.is_some(),
            is_self: u.id == actor.id,
            is_last_admin: active_admin(u) && admins == 1,
            google_email: google.remove(&u.id),
        })
        .collect();
    let invites = repo::account_links::pending_invites(&db.read, &db::timestamp(now))
        .await?
        .into_iter()
        .map(|l| PendingInvite {
            id: l.id,
            display_name: l.display_name.unwrap_or_default(),
            email: l.email,
            role: Role::parse(l.role.as_deref().unwrap_or_default()),
            created_at: l.created_at,
            expires_at: l.expires_at,
        })
        .collect();
    Ok(Members { people, invites })
}

/// What a person's sheet says besides the list row (admins only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonFacts {
    /// When the account was made, stored timestamp format.
    pub joined_at: String,
    /// Posts by the account, not counting the trash.
    pub post_count: i64,
}

/// The join date and post count of account `user_id`; `NotFound` for an
/// unknown account.
pub async fn person_facts(
    db: &Db,
    actor: &User,
    user_id: i64,
) -> Result<PersonFacts, ServiceError> {
    access::require_admin(actor)?;
    let (joined_at, post_count) = repo::users::joined_and_post_count(&db.read, user_id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    Ok(PersonFacts {
        joined_at,
        post_count,
    })
}

/// How many invites are pending at `now` (admins only), for the phone
/// menu's badge.
pub async fn pending_invite_count(
    db: &Db,
    actor: &User,
    now: Timestamp,
) -> Result<i64, ServiceError> {
    access::require_admin(actor)?;
    Ok(repo::account_links::count_pending_invites(&db.read, &db::timestamp(now)).await?)
}

/// The people a post list can be filtered by (for those who see every
/// post): id, display name and whether the account is locked, by name.
pub async fn post_authors(db: &Db, actor: &User) -> Result<Vec<PostAuthor>, ServiceError> {
    access::require(actor, Perm::PostEditAny)?;
    let mut people: Vec<PostAuthor> = repo::users::list_all(&db.read)
        .await?
        .into_iter()
        .map(|u| PostAuthor {
            id: u.id,
            display_name: u.display_name,
            locked: u.disabled_at.is_some(),
        })
        .collect();
    people.sort_by_key(|p| p.display_name.to_lowercase());
    Ok(people)
}

/// One choice of the post list's author filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostAuthor {
    pub id: i64,
    pub display_name: String,
    pub locked: bool,
}

#[cfg(test)]
mod tests {
    use super::super::testing::{
        add_session, audit, is_conflict, member, reload, root, sessions_of,
    };
    use super::super::*;
    use super::*;
    use crate::db::test_db;

    #[tokio::test]
    async fn last_admin_cannot_be_demoted_or_locked() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let b = member(&db, "binh", "admin").await;
        let now = jiff::Timestamp::now();
        let before = list(&db, &a, now).await.unwrap();
        assert!(before.people.iter().all(|p| !p.is_last_admin));

        change_role(&db, &a, b.id, Role::Editor).await.unwrap();
        // `b` still holds a request made while it was an admin.
        assert!(is_conflict(
            &change_role(&db, &b, a.id, Role::Author).await,
            "last_admin"
        ));
        assert!(is_conflict(&lock(&db, &b, a.id).await, "last_admin"));
        assert_eq!(repo::users::count_active_admins(&db.read).await.unwrap(), 1);
        assert_eq!(reload(&db, a.id).await.role, "admin");

        let after = list(&db, &a, now).await.unwrap();
        let me = after.people.iter().find(|p| p.id == a.id).unwrap();
        assert!(me.is_last_admin && me.is_self);
        let other = after.people.iter().find(|p| p.id == b.id).unwrap();
        assert!(!other.is_last_admin && !other.is_self);
        assert_eq!(other.role, Role::Editor);
    }

    #[tokio::test]
    async fn cannot_change_own_role_or_lock_self() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        member(&db, "binh", "admin").await;
        assert!(is_conflict(
            &change_role(&db, &a, a.id, Role::Editor).await,
            "self"
        ));
        assert!(is_conflict(&lock(&db, &a, a.id).await, "self"));
        assert!(is_conflict(
            &sign_out_everywhere(&db, &a, a.id).await,
            "self"
        ));
        let me = reload(&db, a.id).await;
        assert_eq!(me.role, "admin");
        assert!(me.disabled_at.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_demotions_keep_one_admin() {
        for _ in 0..3 {
            let (_dir, db) = test_db().await;
            let a = root(&db).await;
            let b = member(&db, "binh", "admin").await;
            // Hold the write connection while both requests start, so each
            // does everything it does before taking the lock (a count read
            // outside the transaction would see two admins in both).
            let gate = db.write.begin_with("BEGIN IMMEDIATE").await.unwrap();
            let spawn = |actor: User, target: i64| {
                let db = db.clone();
                tokio::spawn(async move { change_role(&db, &actor, target, Role::Author).await })
            };
            let one = spawn(a.clone(), b.id);
            let two = spawn(b.clone(), a.id);
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            gate.rollback().await.unwrap();
            let results = [one.await.unwrap(), two.await.unwrap()];
            let ok = results.iter().filter(|r| r.is_ok()).count();
            assert_eq!(ok, 1, "{results:?}");
            assert!(results.iter().any(|r| is_conflict(r, "last_admin")));
            assert_eq!(repo::users::count_active_admins(&db.read).await.unwrap(), 1);
        }
    }

    #[tokio::test]
    async fn role_change_and_lock_delete_sessions() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let c = member(&db, "chi", "author").await;
        add_session(&db, c.id, "1").await;
        add_session(&db, c.id, "2").await;
        change_role(&db, &a, c.id, Role::Editor).await.unwrap();
        assert_eq!(sessions_of(&db, c.id).await, 0);
        let changed = audit(&db, "user.role_changed").await;
        assert_eq!(changed.len(), 1);
        assert!(
            changed[0].contains(r#""from":"author""#) && changed[0].contains(r#""to":"editor""#)
        );

        add_session(&db, c.id, "3").await;
        lock(&db, &a, c.id).await.unwrap();
        assert_eq!(sessions_of(&db, c.id).await, 0);
        assert!(reload(&db, c.id).await.disabled_at.is_some());
        let listed = list(&db, &a, jiff::Timestamp::now()).await.unwrap();
        assert!(listed.people.iter().any(|p| p.id == c.id && p.locked));
        unlock(&db, &a, c.id).await.unwrap();
        assert!(reload(&db, c.id).await.disabled_at.is_none());
        assert_eq!(audit(&db, "user.enabled").await.len(), 1);

        add_session(&db, c.id, "4").await;
        add_session(&db, a.id, "mine").await;
        sign_out_everywhere(&db, &a, c.id).await.unwrap();
        assert_eq!(sessions_of(&db, c.id).await, 0);
        assert!(sessions_of(&db, a.id).await > 0);
        assert_eq!(
            audit(&db, "user.sessions_revoked").await,
            [r#"{"count":1}"#]
        );
    }

    #[tokio::test]
    async fn lock_revokes_creator_links() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let b = member(&db, "binh", "admin").await;
        let c = member(&db, "chi", "author").await;
        let now = jiff::Timestamp::now();
        let inv = invite(&db, &a, "lan@example.com", Role::Admin, now)
            .await
            .unwrap();
        let reset = create_reset_link(&db, &a, c.id, now).await.unwrap();
        lock(&db, &b, a.id).await.unwrap();
        assert!(matches!(
            open_link(&db, LinkKind::Invite, &inv.token, now).await,
            Err(ServiceError::NotFound)
        ));
        assert!(matches!(
            open_link(&db, LinkKind::Reset, &reset.token, now).await,
            Err(ServiceError::NotFound)
        ));
        assert_eq!(
            audit(&db, "user.disabled").await,
            [r#"{"links_revoked":2}"#]
        );

        // Demoting an admin revokes their links too.
        unlock(&db, &b, a.id).await.unwrap();
        let again = invite(&db, &a, "minh@example.com", Role::Author, now)
            .await
            .unwrap();
        change_role(&db, &b, a.id, Role::Editor).await.unwrap();
        assert!(
            open_link(&db, LinkKind::Invite, &again.token, now)
                .await
                .is_err()
        );
        let changed = audit(&db, "user.role_changed").await;
        assert!(changed[0].contains(r#""links_revoked":1"#), "{changed:?}");
    }
}
