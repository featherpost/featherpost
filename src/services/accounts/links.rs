//! Account links: their kinds, insert and open, password reset links,
//! the link email, and the purge of old links.

use jiff::Timestamp;
use serde_json::json;
use sqlx::SqliteExecutor;

use crate::db::{self, Db};
use crate::render::i18n::{self, Locale};
use crate::repo::{self, account_links::AccountLink, users::User};
use crate::security::permissions::Role;
use crate::security::{passwords, tokens};
use crate::services::auth::Tx;
use crate::services::senders::{SEND_TIMEOUT, Senders, redact};
use crate::services::{ServiceError, access};

use super::invites::{active_user, invite_page};
use super::members::still_admin;
use super::{LINK_KEEP, RESET_TTL, audit, commit, target};

/// The two kinds of link, as stored in `account_links.kind` and used in
/// their paths (`/admin/invite/…`, `/admin/reset/…`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Invite,
    Reset,
}

impl LinkKind {
    /// The stored value, also the path segment.
    pub fn code(self) -> &'static str {
        match self {
            Self::Invite => "invite",
            Self::Reset => "reset",
        }
    }

    fn parse(code: &str) -> Option<Self> {
        match code {
            "invite" => Some(Self::Invite),
            "reset" => Some(Self::Reset),
            _ => None,
        }
    }
}

/// A link just made. `token` is shown once and never stored.
pub struct NewLink {
    pub id: i64,
    pub token: String,
    /// Stored timestamp format (UTC).
    pub expires_at: String,
}

/// Without the token: a log line must not carry a working link.
impl std::fmt::Debug for NewLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewLink")
            .field("id", &self.id)
            .field("token", &"<hidden>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// What a live link's page shows: the invited name and role, or the
/// account whose password is reset.
#[derive(Debug)]
pub struct OpenLink {
    /// The link's row ID.
    pub id: i64,
    /// The account's name for a reset; for an invite the name typed before
    /// invites carried an email, empty since.
    pub display_name: String,
    pub role: Role,
    /// The Google address an invite is bound to; `None` for a reset and for
    /// an invite made before invites carried one (it cannot be accepted).
    pub email: Option<String>,
    /// Stored timestamp format (UTC).
    pub expires_at: String,
    /// The display name of the administrator who made the link, while that
    /// account exists.
    pub invited_by: Option<String>,
}

/// The link of `token` when it is live at `now` (and of `kind`, when given).
async fn live_link(
    conn: impl SqliteExecutor<'_>,
    kind: Option<LinkKind>,
    token: &str,
    now: Timestamp,
) -> Result<Option<AccountLink>, ServiceError> {
    // Found by the SHA-256 of the token (an exact match on a unique
    // column): timing reveals at most something about the hash, never the
    // token, so there is no second comparison to make here.
    let hash = tokens::sha256_hex(token);
    let Some(link) = repo::account_links::find_by_hash(conn, &hash).await? else {
        return Ok(None);
    };
    let alive = kind.is_none_or(|k| link.kind == k.code()) && is_live(&link, now);
    Ok(alive.then_some(link))
}

/// Unused, unrevoked and not expired at `now`.
pub(super) fn is_live(link: &AccountLink, now: Timestamp) -> bool {
    link.used_at.is_none()
        && link.revoked_at.is_none()
        && link
            .expires_at
            .parse::<Timestamp>()
            .is_ok_and(|expires| expires > now)
}

/// Store a new link made by `actor`, live until `expires`; `invite` is
/// the address and role of an invite.
pub(super) async fn insert_link(
    tx: &mut Tx,
    kind: LinkKind,
    user_id: Option<i64>,
    invite: Option<(&str, Role)>,
    actor: &User,
    expires: Timestamp,
) -> Result<NewLink, ServiceError> {
    let token = tokens::random_hex();
    let expires_at = db::timestamp(expires);
    let id = repo::account_links::insert(
        &mut **tx,
        kind.code(),
        &tokens::sha256_hex(&token),
        user_id,
        None,
        invite.map(|(_, role)| role.code()),
        Some(actor.id),
        &expires_at,
        invite.map(|(email, _)| email),
    )
    .await?;
    Ok(NewLink {
        id,
        token,
        expires_at,
    })
}

/// What the public link page shows, when the link is live at `now`; any
/// dead link (unknown, used, revoked, expired, another kind, a reset for a
/// locked account) is `NotFound`.
pub async fn open_link(
    db: &Db,
    kind: LinkKind,
    token: &str,
    now: Timestamp,
) -> Result<OpenLink, ServiceError> {
    let link = live_link(&db.read, Some(kind), token, now)
        .await?
        .ok_or(ServiceError::NotFound)?;
    match kind {
        LinkKind::Invite => invite_page(db, link).await,
        LinkKind::Reset => {
            let invited_by = made_by(db, &link).await?;
            let user = active_user(&db.read, link.user_id).await?;
            Ok(OpenLink {
                id: link.id,
                display_name: user.display_name,
                role: Role::parse(&user.role),
                email: None,
                expires_at: link.expires_at,
                invited_by,
            })
        }
    }
}

/// The display name of the administrator who made `link`, while that
/// account exists.
pub(super) async fn made_by(db: &Db, link: &AccountLink) -> Result<Option<String>, ServiceError> {
    Ok(match link.created_by {
        Some(id) => repo::users::find_by_id(&db.read, id)
            .await?
            .map(|u| u.display_name),
        None => None,
    })
}

/// Make a password reset link for the account `user_id`, live for
/// [`RESET_TTL`] from `now`; earlier unused reset links for it stop
/// working. Refused (`Conflict("locked")`) for a locked account.
pub async fn create_reset_link(
    db: &Db,
    actor: &User,
    user_id: i64,
    now: Timestamp,
) -> Result<NewLink, ServiceError> {
    access::require_admin(actor)?;
    let mut tx = db.begin_immediate().await?;
    still_admin(&mut *tx, actor).await?;
    let user = target(&mut *tx, user_id).await?;
    if user.disabled_at.is_some() {
        return Err(ServiceError::Conflict("locked"));
    }
    repo::account_links::revoke_resets_for(&mut *tx, user.id, &db::timestamp(now)).await?;
    let link = insert_link(
        &mut tx,
        LinkKind::Reset,
        Some(user.id),
        None,
        actor,
        now + RESET_TTL,
    )
    .await?;
    let detail = json!({ "link": link.id });
    audit(
        &mut *tx,
        actor.id,
        "user.reset_link_created",
        user.id,
        &detail,
    )
    .await?;
    commit(tx).await?;
    Ok(link)
}

/// Set a new password through a reset link: every session of the account
/// ends and the link is used up (one transaction).
pub async fn reset_password(
    db: &Db,
    token: &str,
    password: &str,
    confirm: &str,
    now: Timestamp,
) -> Result<(), ServiceError> {
    open_link(db, LinkKind::Reset, token, now).await?;
    if password != confirm {
        return Err(ServiceError::PasswordMismatch);
    }
    passwords::check_policy(password).map_err(ServiceError::Password)?;
    let hash = passwords::hash(password.to_string()).await?;

    let mut tx = db.begin_immediate().await?;
    let link = live_link(&mut *tx, Some(LinkKind::Reset), token, now)
        .await?
        .ok_or(ServiceError::NotFound)?;
    let user = active_user(&mut *tx, link.user_id).await?;
    repo::users::set_password(&mut *tx, user.id, &hash).await?;
    let ended = repo::sessions::delete_for_user_except(&mut *tx, user.id, None).await?;
    if !repo::account_links::mark_used(&mut *tx, link.id, None, &db::timestamp(now)).await? {
        return Err(ServiceError::NotFound);
    }
    let detail = json!({ "sessions_ended": ended });
    audit(
        &mut *tx,
        user.id,
        "account.password_reset",
        user.id,
        &detail,
    )
    .await?;
    commit(tx).await
}

/// "Gửi qua email": send a live link (`token`, shown once to the admin),
/// when SMTP is configured (else `Conflict("email_off")`). An invite goes
/// to the address it is bound to (`to` is ignored; an old invite without
/// one is `Conflict("invite_old")`); a reset link goes to `to`, which is
/// not stored. The audit row only records that an email went. `link_base`
/// is the admin's `https://host`.
#[allow(clippy::too_many_arguments)]
pub async fn send_link_email(
    db: &Db,
    senders: &dyn Senders,
    actor: &User,
    token: &str,
    link_base: &str,
    to: &str,
    now: Timestamp,
) -> Result<(), ServiceError> {
    access::require_admin(actor)?;
    if !senders.email_configured() {
        return Err(ServiceError::Conflict("email_off"));
    }
    still_admin(&db.read, actor).await?;
    let link = live_link(&db.read, None, token, now)
        .await?
        .ok_or(ServiceError::NotFound)?;
    let kind = LinkKind::parse(&link.kind).ok_or(ServiceError::NotFound)?;
    let to = match kind {
        LinkKind::Invite => link
            .email
            .clone()
            .ok_or(ServiceError::Conflict("invite_old"))?,
        LinkKind::Reset => {
            let to = to.trim();
            if !crate::services::alerts::valid_email(to) {
                return Err(ServiceError::InvalidInput("error.link_email"));
            }
            to.to_string()
        }
    };
    let to = to.as_str();
    // A reset link of an account locked since is dead too.
    open_link(db, kind, token, now).await?;

    let site = crate::services::settings::site(db).await?;
    let locale = Locale::from_code(site.language.code()).unwrap_or(Locale::En);
    let url = format!(
        "{}/admin/{}/{token}",
        link_base.trim_end_matches('/'),
        kind.code()
    );
    let fill = |key: &str| {
        let template = i18n::translate(locale, key).unwrap_or_default();
        i18n::fill(template, |name| match name {
            "site" => Some(site.title.clone()),
            "name" => Some(actor.display_name.clone()),
            "url" => Some(url.clone()),
            _ => None,
        })
    };
    let subject = fill(&format!("members.email_{}_subject", kind.code()));
    let body = fill(&format!("members.email_{}_body", kind.code()));
    let recipients = [to.to_string()];
    let sent = tokio::time::timeout(
        SEND_TIMEOUT,
        senders.send_email(&recipients, &subject, &body),
    )
    .await
    .unwrap_or_else(|_| Err("timed out".to_string()));
    if let Err(err) = sent {
        let err = redact(&err, &[to, token]);
        tracing::warn!(error = %err, link = link.id, "sending a link by email failed");
        return Err(ServiceError::Refused {
            key: "error.link_email_failed",
            detail: None,
        });
    }
    let action = match kind {
        LinkKind::Invite => "user.invite_email_sent",
        LinkKind::Reset => "user.reset_email_sent",
    };
    audit(&db.write, actor.id, action, link.id, &json!({})).await
}

/// Delete used, revoked or expired links made more than [`LINK_KEEP`]
/// before `now`; returns how many. Run hourly by the maintenance job.
pub async fn purge_links(db: &Db, now: Timestamp) -> Result<u64, ServiceError> {
    let cutoff = db::timestamp(now - LINK_KEEP);
    Ok(repo::account_links::purge_older_than(&db.write, &cutoff).await?)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{
        NEW_PW, PW, add_session, audit, hours, is_conflict, member, reload, root, secs,
        sessions_of, setup_for,
    };
    use super::super::*;
    use super::*;
    use crate::db::{test_db, timestamp};
    use crate::services::auth;
    use crate::services::senders::BoxFuture;
    use std::sync::Mutex;

    #[tokio::test]
    async fn debug_output_hides_tokens() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        let link = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let shown = format!("{link:?}");
        assert!(!shown.contains(&link.token), "{shown}");
        let setup = setup_for(&db, link.id, "lan@example.com", now).await;
        let shown = format!("{setup:?}");
        assert!(!shown.contains("lan@"), "{shown}");
        let session = accept_invite(&db, &setup, "Lan", "lan", PW, PW, None, now)
            .await
            .unwrap();
        let shown = format!("{session:?}");
        assert!(!shown.contains(&session.token), "{shown}");
    }

    #[tokio::test]
    async fn reset_expires_after_1_hour() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let c = member(&db, "chi", "author").await;
        let now = jiff::Timestamp::now();
        let link = create_reset_link(&db, &a, c.id, now).await.unwrap();
        assert_eq!(link.expires_at, timestamp(now + RESET_TTL));
        let late = now + hours(1) + secs(1);
        assert!(matches!(
            reset_password(&db, &link.token, NEW_PW, NEW_PW, late).await,
            Err(ServiceError::NotFound)
        ));
        assert_eq!(reload(&db, c.id).await.password_hash.as_deref(), Some("x"));

        add_session(&db, c.id, "s1").await;
        let open = open_link(&db, LinkKind::Reset, &link.token, now)
            .await
            .unwrap();
        assert_eq!(open.display_name, "chi");
        reset_password(&db, &link.token, NEW_PW, NEW_PW, now + secs(3599))
            .await
            .unwrap();
        assert_eq!(sessions_of(&db, c.id).await, 0);
        assert!(auth::sign_in(&db, "chi", NEW_PW, None).await.is_ok());
        assert_eq!(audit(&db, "account.password_reset").await.len(), 1);
        assert_eq!(audit(&db, "user.reset_link_created").await.len(), 1);
        // Used once only.
        assert!(matches!(
            reset_password(&db, &link.token, PW, PW, now).await,
            Err(ServiceError::NotFound)
        ));
    }

    #[tokio::test]
    async fn new_reset_link_replaces_the_old_one() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let c = member(&db, "chi", "author").await;
        let now = jiff::Timestamp::now();
        let first = create_reset_link(&db, &a, c.id, now).await.unwrap();
        let second = create_reset_link(&db, &a, c.id, now).await.unwrap();
        assert!(
            open_link(&db, LinkKind::Reset, &first.token, now)
                .await
                .is_err()
        );
        assert!(
            open_link(&db, LinkKind::Reset, &second.token, now)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn locked_account_reset_refused() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let c = member(&db, "chi", "author").await;
        let now = jiff::Timestamp::now();
        let early = create_reset_link(&db, &a, c.id, now).await.unwrap();
        lock(&db, &a, c.id).await.unwrap();
        assert!(matches!(
            create_reset_link(&db, &a, c.id, now).await,
            Err(ServiceError::Conflict("locked"))
        ));
        // A link made before the lock no longer works either.
        assert!(matches!(
            open_link(&db, LinkKind::Reset, &early.token, now).await,
            Err(ServiceError::NotFound)
        ));
        assert!(matches!(
            reset_password(&db, &early.token, NEW_PW, NEW_PW, now).await,
            Err(ServiceError::NotFound)
        ));
        assert_eq!(reload(&db, c.id).await.password_hash.as_deref(), Some("x"));
    }

    #[tokio::test]
    async fn purge_links_keeps_recent_rows() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        let revoked = invite(&db, &a, "old@example.com", Role::Author, now)
            .await
            .unwrap();
        revoke_invite(&db, &a, revoked.id, now).await.unwrap();
        let used = invite(&db, &a, "used@example.com", Role::Author, now)
            .await
            .unwrap();
        let setup = setup_for(&db, used.id, "used@example.com", now).await;
        accept_invite(&db, &setup, "Used", "used", PW, PW, None, now)
            .await
            .unwrap();
        invite(&db, &a, "live@example.com", Role::Author, now)
            .await
            .unwrap();
        assert_eq!(purge_links(&db, now).await.unwrap(), 0);
        assert_eq!(purge_links(&db, now + hours(24 * 89)).await.unwrap(), 0);
        // 90 days on, the live invite is kept while it has not expired
        // before the cutoff; three days on top, it has.
        assert_eq!(purge_links(&db, now + hours(24 * 91)).await.unwrap(), 2);
        assert_eq!(purge_links(&db, now + hours(24 * 93)).await.unwrap(), 1);
    }

    #[derive(Default)]
    struct FakeMail {
        configured: bool,
        sent: Mutex<Vec<(String, String)>>,
    }

    impl Senders for FakeMail {
        fn email_configured(&self) -> bool {
            self.configured
        }
        fn telegram_configured(&self) -> bool {
            false
        }
        fn send_email<'a>(
            &'a self,
            to: &'a [String],
            subject: &'a str,
            body: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            self.sent
                .lock()
                .unwrap()
                .push((to.join(","), format!("{subject}\n{body}")));
            Box::pin(async { Ok(()) })
        }
        fn send_telegram<'a>(
            &'a self,
            _chat: &'a str,
            _thread: Option<&'a str>,
            _text: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Err("no".to_string()) })
        }
        fn latest_release(
            &self,
        ) -> BoxFuture<'_, Result<crate::services::updates::Release, String>> {
            Box::pin(async { Err("no".to_string()) })
        }
    }

    #[tokio::test]
    async fn link_email_needs_smtp_and_audits_without_address() {
        let (_dir, db) = test_db().await;
        let a = root(&db).await;
        let now = jiff::Timestamp::now();
        let link = invite(&db, &a, "lan@example.com", Role::Author, now)
            .await
            .unwrap();
        let c = member(&db, "chi", "author").await;
        let reset = create_reset_link(&db, &a, c.id, now).await.unwrap();
        let base = "https://admin.example.com";
        let off = FakeMail::default();
        assert!(is_conflict(
            &send_link_email(&db, &off, &a, &link.token, base, "lan@example.com", now).await,
            "email_off"
        ));
        let on = FakeMail {
            configured: true,
            ..FakeMail::default()
        };
        // A reset link goes to the address typed, which must be one.
        assert!(matches!(
            send_link_email(&db, &on, &a, &reset.token, base, "not an address", now).await,
            Err(ServiceError::InvalidInput("error.link_email"))
        ));
        assert!(matches!(
            send_link_email(&db, &on, &a, "deadbeef", base, "lan@example.com", now).await,
            Err(ServiceError::NotFound)
        ));
        let e = member(&db, "ed", "editor").await;
        assert!(matches!(
            send_link_email(&db, &on, &e, &link.token, base, "lan@example.com", now).await,
            Err(ServiceError::NotFound)
        ));
        // An invite goes to its own address, whatever is typed.
        send_link_email(&db, &on, &a, &link.token, base, "other@example.com", now)
            .await
            .unwrap();
        let sent = on.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "lan@example.com");
        assert!(
            sent[0]
                .1
                .contains(&format!("{base}/admin/invite/{}", link.token))
        );
        // An invite made before invites carried an email has nowhere to go.
        let old_token = tokens::random_hex();
        repo::account_links::insert(
            &db.write,
            "invite",
            &tokens::sha256_hex(&old_token),
            None,
            Some("Old"),
            Some("author"),
            Some(a.id),
            &timestamp(now + INVITE_TTL),
            None,
        )
        .await
        .unwrap();
        assert!(matches!(
            send_link_email(&db, &on, &a, &old_token, base, "lan@example.com", now).await,
            Err(ServiceError::Conflict("invite_old"))
        ));
        let rows = audit(&db, "user.invite_email_sent").await;
        assert_eq!(rows.len(), 1);
        let all: Vec<String> =
            sqlx::query_scalar("SELECT detail || COALESCE(target, '') FROM audit_log")
                .fetch_all(&db.read)
                .await
                .unwrap();
        assert!(
            all.iter()
                .all(|d| !d.contains("lan@example.com") && !d.contains(&link.token))
        );
    }
}
