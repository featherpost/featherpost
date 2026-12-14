//! Invites: sent, renewed, revoked, opened and accepted, with a password
//! or a Google account.

use jiff::Timestamp;
use serde_json::json;
use sqlx::SqliteExecutor;

use crate::db::{self, Db};
use crate::repo::{self, account_links::AccountLink, user_identities as identities, users::User};
use crate::security::permissions::Role;
use crate::security::{oauth_state, passwords};
use crate::services::auth::{self, NewSession, Tx, USERNAME_MAX, valid_text, valid_username};
use crate::services::google::IdClaims;
use crate::services::{ServiceError, access, user_identities};

use super::links::{LinkKind, NewLink, OpenLink, insert_link, is_live, made_by};
use super::members::still_admin;
use super::{GOOGLE, INVITE_TTL, InviteSetup, audit, commit};

/// The invite `link_id` when it is live at `now`, else `NotFound`.
async fn live_invite(
    conn: impl SqliteExecutor<'_>,
    link_id: i64,
    now: Timestamp,
) -> Result<AccountLink, ServiceError> {
    repo::account_links::find_by_id(conn, link_id)
        .await?
        .filter(|l| l.kind == LinkKind::Invite.code() && is_live(l, now))
        .ok_or(ServiceError::NotFound)
}

/// An invitee's address: trimmed, lower-cased, one `@` with text on both
/// sides, at most 254 characters, else `InvalidInput("error.invite_email")`.
fn invite_email(email: &str) -> Result<String, ServiceError> {
    let email = email.trim().to_lowercase();
    if crate::services::alerts::valid_email(&email) {
        Ok(email)
    } else {
        Err(ServiceError::InvalidInput("error.invite_email"))
    }
}

/// Make a one-time invite link bound to `email` with `role` (admins only),
/// live for [`INVITE_TTL`] from `now`. Only the Google account of that
/// address can accept it. Refused when the address is already linked to
/// an account or has a pending invite.
pub async fn invite(
    db: &Db,
    actor: &User,
    email: &str,
    role: Role,
    now: Timestamp,
) -> Result<NewLink, ServiceError> {
    access::require_admin(actor)?;
    let email = invite_email(email)?;
    let mut tx = db.begin_immediate().await?;
    still_admin(&mut *tx, actor).await?;
    if identities::email_linked(&mut *tx, GOOGLE, &email).await? {
        return Err(ServiceError::InvalidInput("error.invite_email_has_account"));
    }
    let stamp = db::timestamp(now);
    if repo::account_links::pending_invite_with_email(&mut *tx, &email, &stamp)
        .await?
        .is_some()
    {
        return Err(ServiceError::InvalidInput("error.invite_email_pending"));
    }
    let link = insert_link(
        &mut tx,
        LinkKind::Invite,
        None,
        Some((&email, role)),
        actor,
        now + INVITE_TTL,
    )
    .await?;
    let detail = json!({ "role": role.code() });
    audit(&mut *tx, actor.id, "user.invited", link.id, &detail).await?;
    commit(tx).await?;
    Ok(link)
}

/// The unused, unrevoked invite `link_id` (expired is fine), or `NotFound`.
async fn open_invite(tx: &mut Tx, link_id: i64) -> Result<AccountLink, ServiceError> {
    repo::account_links::find_by_id(&mut **tx, link_id)
        .await?
        .filter(|l| l.kind == "invite" && l.used_at.is_none() && l.revoked_at.is_none())
        .ok_or(ServiceError::NotFound)
}

/// "Tạo link mới": revoke the invite and make a new link with the same
/// email and role, live for [`INVITE_TTL`] from `now`. An invite made
/// before invites carried an email cannot be renewed
/// (`Conflict("invite_old")`), only revoked.
pub async fn renew_invite(
    db: &Db,
    actor: &User,
    link_id: i64,
    now: Timestamp,
) -> Result<NewLink, ServiceError> {
    access::require_admin(actor)?;
    let mut tx = db.begin_immediate().await?;
    still_admin(&mut *tx, actor).await?;
    let old = open_invite(&mut tx, link_id).await?;
    let Some(email) = old.email else {
        return Err(ServiceError::Conflict("invite_old"));
    };
    if !repo::account_links::revoke(&mut *tx, old.id, &db::timestamp(now)).await? {
        return Err(ServiceError::NotFound);
    }
    let role = Role::parse(old.role.as_deref().unwrap_or_default());
    let link = insert_link(
        &mut tx,
        LinkKind::Invite,
        None,
        Some((&email, role)),
        actor,
        now + INVITE_TTL,
    )
    .await?;
    let detail = json!({ "replaces": old.id });
    audit(&mut *tx, actor.id, "user.invite_renewed", link.id, &detail).await?;
    commit(tx).await?;
    Ok(link)
}

/// "Huỷ lời mời": revoke an unused invite.
pub async fn revoke_invite(
    db: &Db,
    actor: &User,
    link_id: i64,
    now: Timestamp,
) -> Result<(), ServiceError> {
    access::require_admin(actor)?;
    let mut tx = db.begin_immediate().await?;
    still_admin(&mut *tx, actor).await?;
    let link = open_invite(&mut tx, link_id).await?;
    if !repo::account_links::revoke(&mut *tx, link.id, &db::timestamp(now)).await? {
        return Err(ServiceError::NotFound);
    }
    audit(
        &mut *tx,
        actor.id,
        "user.invite_revoked",
        link.id,
        &json!({}),
    )
    .await?;
    commit(tx).await
}

/// What the invite page shows for the invite `link_id`, when it is live at
/// `now` (for the pages after Google, which know the row, not the token);
/// else `NotFound`.
pub async fn open_invite_by_id(
    db: &Db,
    link_id: i64,
    now: Timestamp,
) -> Result<OpenLink, ServiceError> {
    let link = live_invite(&db.read, link_id, now).await?;
    invite_page(db, link).await
}

pub(super) async fn invite_page(db: &Db, link: AccountLink) -> Result<OpenLink, ServiceError> {
    let invited_by = made_by(db, &link).await?;
    Ok(OpenLink {
        id: link.id,
        display_name: link.display_name.unwrap_or_default(),
        role: Role::parse(link.role.as_deref().unwrap_or_default()),
        email: link.email,
        expires_at: link.expires_at,
        invited_by,
    })
}

/// The unlocked account `id`, else `NotFound`.
pub(super) async fn active_user(
    conn: impl SqliteExecutor<'_>,
    id: Option<i64>,
) -> Result<User, ServiceError> {
    let Some(id) = id else {
        return Err(ServiceError::NotFound);
    };
    repo::users::find_by_id(conn, id)
        .await?
        .filter(|u| u.disabled_at.is_none())
        .ok_or(ServiceError::NotFound)
}

/// Two addresses of the same mailbox: compared without regard to case,
/// and for Gmail the way Gmail delivers (dots and a `+tag` in the name do
/// not count, and `googlemail.com` is `gmail.com`), so an invite typed as
/// `firstlast@gmail.com` matches the `first.last@gmail.com` Google reports.
fn same_email(a: &str, b: &str) -> bool {
    mailbox(a) == mailbox(b)
}

/// The mailbox an address delivers to, for [`same_email`].
fn mailbox(address: &str) -> String {
    let address = address.trim().to_lowercase();
    let Some((name, domain)) = address.rsplit_once('@') else {
        return address;
    };
    if domain != "gmail.com" && domain != "googlemail.com" {
        return address;
    }
    let name = name.split('+').next().unwrap_or_default().replace('.', "");
    format!("{name}@gmail.com")
}

/// Step 1 of accepting an invite, after Google: the invite `link_id` must be
/// live at `now` (else `NotFound`), carry an email (else
/// `Conflict("invite_old")`) equal to the verified address in `claims`
/// (else `Conflict("google_wrong_account")`), and the Google account must
/// not be linked to an account yet (else `Conflict("google_taken")`).
/// Writes nothing but the audit row of a conflict (`auth.login_failed`,
/// `{method: google, purpose: invite, reason}`, no user, no email).
pub async fn check_invite_google(
    db: &Db,
    link_id: i64,
    claims: &IdClaims,
    now: Timestamp,
) -> Result<InviteSetup, ServiceError> {
    let result = invite_google_setup(db, link_id, claims, now).await;
    if let Err(ServiceError::Conflict(code)) = &result {
        user_identities::audit_refusal(&db.write, None, "invite", code).await?;
    }
    result
}

async fn invite_google_setup(
    db: &Db,
    link_id: i64,
    claims: &IdClaims,
    now: Timestamp,
) -> Result<InviteSetup, ServiceError> {
    let link = live_invite(&db.read, link_id, now).await?;
    let Some(email) = link.email else {
        return Err(ServiceError::Conflict("invite_old"));
    };
    if !same_email(&email, &claims.email) {
        return Err(ServiceError::Conflict("google_wrong_account"));
    }
    if identities::find_by_subject(&db.read, GOOGLE, &claims.sub)
        .await?
        .is_some()
    {
        return Err(ServiceError::Conflict("google_taken"));
    }
    Ok(InviteSetup {
        link_id: link.id,
        subject: claims.sub.clone(),
        email: email.trim().to_lowercase(),
        name: claims.name.clone(),
        expires_at: now.as_second() + oauth_state::INVITE_SETUP_TTL_SECS,
    })
}

/// A free username suggested from `email`: its local part, lower-cased,
/// without the characters a username cannot have, or `user` when fewer
/// than 3 characters are left; then `lan`, `lan2`, `lan3`… until one is free.
pub async fn suggest_username(db: &Db, email: &str) -> Result<String, ServiceError> {
    let local = email.trim().split('@').next().unwrap_or_default();
    // Room for a number after it.
    let mut base: String = local
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(USERNAME_MAX - 8)
        .collect();
    if base.len() < 3 {
        base = "user".to_string();
    }
    let mut candidate = base.clone();
    let mut n = 2_u32;
    while repo::users::find_by_username(&db.read, &candidate)
        .await?
        .is_some()
    {
        candidate = format!("{base}{n}");
        n += 1;
    }
    Ok(candidate)
}

/// The invite of `setup` when it is live at `now` and still bound to the
/// address Google confirmed, else `NotFound`.
async fn setup_invite(
    conn: impl SqliteExecutor<'_>,
    setup: &InviteSetup,
    now: Timestamp,
) -> Result<AccountLink, ServiceError> {
    let link = live_invite(conn, setup.link_id, now).await?;
    match &link.email {
        Some(email) if same_email(email, &setup.email) => Ok(link),
        _ => Err(ServiceError::NotFound),
    }
}

/// Step 2 of accepting an invite (the first-time setup): create the account
/// with the invite's role and a password, link the Google account of
/// `setup`, use up the invite, audit `user.joined` and sign the person in,
/// in one transaction. Like sign-in, the browser's previous session
/// (`old_token`) ends. A dead invite or an expired `setup` is `NotFound`; a
/// Google account linked meanwhile is `Conflict("google_taken")`.
#[allow(clippy::too_many_arguments)]
pub async fn accept_invite(
    db: &Db,
    setup: &InviteSetup,
    display_name: &str,
    username: &str,
    password: &str,
    confirm: &str,
    old_token: Option<&str>,
    now: Timestamp,
) -> Result<NewSession, ServiceError> {
    // A dead invite or setup is refused before the password is hashed.
    if setup.expires_at < now.as_second() {
        return Err(ServiceError::NotFound);
    }
    setup_invite(&db.read, setup, now).await?;
    let username = valid_username(username)?;
    let display_name = valid_text(display_name, 80, "error.display_name")?;
    if password != confirm {
        return Err(ServiceError::PasswordMismatch);
    }
    passwords::check_policy(password).map_err(ServiceError::Password)?;
    let hash = passwords::hash(password.to_string()).await?;

    let mut tx = db.begin_immediate().await?;
    let link = setup_invite(&mut *tx, setup, now).await?;
    if identities::find_by_subject(&mut *tx, GOOGLE, &setup.subject)
        .await?
        .is_some()
    {
        return Err(ServiceError::Conflict("google_taken"));
    }
    if repo::users::find_by_username(&mut *tx, username)
        .await?
        .is_some()
    {
        return Err(ServiceError::InvalidInput("error.username_taken"));
    }
    let role = Role::parse(link.role.as_deref().unwrap_or_default());
    let user_id =
        repo::users::insert_with_role(&mut *tx, username, display_name, &hash, role.code()).await?;
    identities::insert(&mut *tx, user_id, GOOGLE, &setup.subject, &setup.email).await?;
    if !repo::account_links::mark_used(&mut *tx, link.id, Some(user_id), &db::timestamp(now))
        .await?
    {
        return Err(ServiceError::NotFound);
    }
    let detail = json!({
        "role": role.code(),
        "invited_by": link.created_by,
        "method": "google",
    });
    audit(&mut *tx, user_id, "user.joined", user_id, &detail).await?;
    let session = auth::start_session(&mut tx, user_id, old_token, now).await?;
    commit(tx).await?;
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{
        PW, add_session, audit, hours, member, reload, root, secs, sessions_of, setup_for,
    };
    use super::super::*;
    use super::*;
    use crate::db::{test_db, timestamp};
    use crate::security::tokens;
    use crate::services::auth;

    #[test]
    fn gmail_addresses_match_the_way_gmail_delivers() {
        assert!(same_email("FirstLast@gmail.com", "first.last@gmail.com"));
        assert!(same_email(
            "first.last+blog@googlemail.com",
            " firstlast@Gmail.com "
        ));
        assert!(!same_email("first@gmail.com", "last@gmail.com"));
        // Other providers keep dots and tags: they may mean other mailboxes.
        assert!(same_email("A.B@Example.com", "a.b@example.com"));
        assert!(!same_email("a.b@example.com", "ab@example.com"));
        assert!(!same_email("a+x@example.com", "a@example.com"));
    }

    #[tokio::test]
    async fn invite_then_accept_creates_user_with_role() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        let link = invite(&db, &a, " Lan@Example.com ", Role::Editor, now)
            .await
            .unwrap();
        assert_eq!(link.expires_at, timestamp(now + INVITE_TTL));
        let open = open_link(&db, LinkKind::Invite, &link.token, now)
            .await
            .unwrap();
        assert_eq!(
            (open.email.as_deref(), open.role),
            (Some("lan@example.com"), Role::Editor)
        );
        // An invite token is not a reset token.
        assert!(matches!(
            open_link(&db, LinkKind::Reset, &link.token, now).await,
            Err(ServiceError::NotFound)
        ));

        let setup = setup_for(&db, link.id, "lan@example.com", now).await;
        let mismatch = accept_invite(&db, &setup, "Lan", "lan", PW, "other words", None, now).await;
        assert!(matches!(mismatch, Err(ServiceError::PasswordMismatch)));
        let taken = accept_invite(&db, &setup, "Lan", "ROOT", PW, PW, None, now).await;
        assert!(matches!(
            taken,
            Err(ServiceError::InvalidInput("error.username_taken"))
        ));
        let s = accept_invite(&db, &setup, "Lan Anh", "lan", PW, PW, None, now)
            .await
            .unwrap();
        let user = reload(&db, s.user_id).await;
        assert_eq!(
            (user.username.as_str(), user.display_name.as_str()),
            ("lan", "Lan Anh")
        );
        assert_eq!(user.role, "editor");
        assert!(user.last_login_at.is_some());
        let signed_in = auth::current_user(&db, &s.token).await.unwrap().unwrap();
        assert_eq!(signed_in.id, user.id);
        assert_eq!(audit(&db, "user.invited").await.len(), 1);
        assert_eq!(audit(&db, "user.joined").await.len(), 1);
        let row = repo::account_links::find_by_hash(&db.read, &tokens::sha256_hex(&link.token))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.user_id, Some(user.id));
        assert!(row.used_at.is_some());
    }

    #[tokio::test]
    async fn accepting_ends_the_browsers_old_session() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        add_session(&db, a.id, "old-browser-session").await;
        add_session(&db, a.id, "other-device").await;
        let before = sessions_of(&db, a.id).await;
        let now = jiff::Timestamp::now();
        let link = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let setup = setup_for(&db, link.id, "lan@example.com", now).await;
        accept_invite(
            &db,
            &setup,
            "Lan",
            "lan",
            PW,
            PW,
            Some("old-browser-session"),
            now,
        )
        .await
        .unwrap();
        // Only the session of the browser that accepted is gone.
        assert_eq!(sessions_of(&db, a.id).await, before - 1);
        let gone = repo::sessions::find_valid(&db.read, &tokens::sha256_hex("old-browser-session"))
            .await
            .unwrap();
        assert!(gone.is_none());
    }

    #[tokio::test]
    async fn open_link_tells_expiry_and_inviter() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        let link = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let open = open_link(&db, LinkKind::Invite, &link.token, now)
            .await
            .unwrap();
        assert_eq!(open.expires_at, link.expires_at);
        assert_eq!(open.invited_by.as_deref(), Some("Root"));
    }

    #[tokio::test]
    async fn invite_expires_after_48_hours() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        let link = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let setup = setup_for(&db, link.id, "lan@example.com", now).await;
        let late = now + INVITE_TTL + secs(1);
        assert!(
            open_link(
                &db,
                LinkKind::Invite,
                &link.token,
                now + hours(48) - secs(1)
            )
            .await
            .is_ok()
        );
        assert!(matches!(
            open_link(&db, LinkKind::Invite, &link.token, late).await,
            Err(ServiceError::NotFound)
        ));
        let accepted = accept_invite(&db, &setup, "Lan", "lan", PW, PW, None, late).await;
        assert!(matches!(accepted, Err(ServiceError::NotFound)));
        assert_eq!(repo::users::count(&db.read).await.unwrap(), 1);
        // An expired invite is no longer pending.
        assert!(list(&db, &a, late).await.unwrap().invites.is_empty());
    }

    #[tokio::test]
    async fn invite_used_twice_refused() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        let link = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let setup = setup_for(&db, link.id, "lan@example.com", now).await;
        accept_invite(&db, &setup, "Lan", "lan", PW, PW, None, now)
            .await
            .unwrap();
        let again = accept_invite(&db, &setup, "Lan", "lan2", PW, PW, None, now).await;
        assert!(matches!(again, Err(ServiceError::NotFound)));
        assert!(matches!(
            open_link(&db, LinkKind::Invite, &link.token, now).await,
            Err(ServiceError::NotFound)
        ));
        assert_eq!(repo::users::count(&db.read).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn revoked_invite_refused() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        let link = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let setup = setup_for(&db, link.id, "lan@example.com", now).await;
        revoke_invite(&db, &a, link.id, now).await.unwrap();
        assert!(matches!(
            accept_invite(&db, &setup, "Lan", "lan", PW, PW, None, now).await,
            Err(ServiceError::NotFound)
        ));
        assert!(matches!(
            revoke_invite(&db, &a, link.id, now).await,
            Err(ServiceError::NotFound)
        ));
        assert_eq!(audit(&db, "user.invite_revoked").await.len(), 1);

        // Renewing revokes the old link and makes a new one, same email and role.
        let first = invite(&db, &a, "minh@example.com", Role::Admin, now)
            .await
            .unwrap();
        let renewed = renew_invite(&db, &a, first.id, now + hours(1))
            .await
            .unwrap();
        assert_ne!(renewed.token, first.token);
        assert_eq!(renewed.expires_at, timestamp(now + hours(1) + INVITE_TTL));
        assert!(
            open_link(&db, LinkKind::Invite, &first.token, now)
                .await
                .is_err()
        );
        let open = open_link(&db, LinkKind::Invite, &renewed.token, now)
            .await
            .unwrap();
        assert_eq!(
            (open.email.as_deref(), open.role),
            (Some("minh@example.com"), Role::Admin)
        );
        assert_eq!(audit(&db, "user.invite_renewed").await.len(), 1);
        let pending = list(&db, &a, now).await.unwrap().invites;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, renewed.id);
    }

    #[tokio::test]
    async fn token_is_stored_hashed() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let c = member(&db, "chi", "author").await;
        let now = jiff::Timestamp::now();
        let inv = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let reset = create_reset_link(&db, &a, c.id, now).await.unwrap();
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT token_hash, kind || expires_at || created_at, display_name FROM account_links",
        )
        .fetch_all(&db.read)
        .await
        .unwrap();
        let audit_rows: Vec<String> = sqlx::query_scalar("SELECT action || detail FROM audit_log")
            .fetch_all(&db.read)
            .await
            .unwrap();
        for token in [&inv.token, &reset.token] {
            assert_eq!(token.len(), 64);
            for (hash, rest, name) in &rows {
                assert!(!hash.contains(token.as_str()));
                assert!(!rest.contains(token.as_str()));
                assert!(!name.clone().unwrap_or_default().contains(token.as_str()));
            }
            assert!(rows.iter().any(|(h, _, _)| *h == tokens::sha256_hex(token)));
            assert!(audit_rows.iter().all(|r| !r.contains(token.as_str())));
        }
    }

    #[tokio::test]
    async fn non_admin_cannot_invite() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        for role in ["editor", "author"] {
            let e = member(&db, role, role).await;
            assert!(matches!(
                invite(&db, &e, "lan@example.com", Role::Author, now).await,
                Err(ServiceError::NotFound)
            ));
            assert!(matches!(
                list(&db, &e, now).await,
                Err(ServiceError::NotFound)
            ));
            assert!(matches!(
                person_facts(&db, &e, a.id).await,
                Err(ServiceError::NotFound)
            ));
            assert!(matches!(
                create_reset_link(&db, &e, a.id, now).await,
                Err(ServiceError::NotFound)
            ));
            for result in [
                change_role(&db, &e, a.id, Role::Author).await,
                lock(&db, &e, a.id).await,
                unlock(&db, &e, a.id).await,
                sign_out_everywhere(&db, &e, a.id).await,
            ] {
                assert!(matches!(result, Err(ServiceError::NotFound)));
            }
        }
        let link = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let e = member(&db, "ed", "editor").await;
        assert!(matches!(
            renew_invite(&db, &e, link.id, now).await,
            Err(ServiceError::NotFound)
        ));
        assert!(matches!(
            revoke_invite(&db, &e, link.id, now).await,
            Err(ServiceError::NotFound)
        ));
        assert_eq!(reload(&db, a.id).await.role, "admin");
    }
}
