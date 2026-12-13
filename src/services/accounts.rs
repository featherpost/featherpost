//! Several accounts: invite and reset links, roles, locks.
//!
//! Links carry a random token; only its SHA-256 is stored, and a link that
//! is unknown, used, revoked or expired is `NotFound` whichever it is.
//! Every change writes its audit row in the same transaction. Changes that
//! read the number of active administrators take SQLite's write lock first
//! ([`Db::begin_immediate`]), so two concurrent demotions cannot both pass.

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sqlx::SqliteExecutor;

use crate::db::{self, Db};
use crate::render::i18n::{self, Locale};
use crate::repo::{self, account_links::AccountLink, user_identities as identities, users::User};
use crate::security::permissions::{Perm, Role};
use crate::security::{passwords, preview, tokens};
use crate::services::auth::{self, NewSession, Tx, USERNAME_MAX, valid_text, valid_username};
use crate::services::google::IdClaims;
use crate::services::senders::{SEND_TIMEOUT, Senders, redact};
use crate::services::{ServiceError, access, google_accounts};

/// What the first-time setup after Google needs, defined beside its signed
/// cookie.
pub use crate::security::preview::InviteSetup;

/// How long an invite link works.
pub const INVITE_TTL: SignedDuration = SignedDuration::from_hours(48);
/// How long a password reset link works.
pub const RESET_TTL: SignedDuration = SignedDuration::from_hours(1);
/// Used, revoked or expired links older than this are deleted.
pub const LINK_KEEP: SignedDuration = SignedDuration::from_hours(24 * 90);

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

/// The provider name of Google identities.
const GOOGLE: &str = "google";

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

async fn commit(tx: Tx) -> Result<(), ServiceError> {
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// `NotFound` unless `actor` is, as stored now, an active administrator
/// (a request made just before the actor was demoted or locked is refused).
pub(super) async fn still_admin(
    conn: impl SqliteExecutor<'_>,
    actor: &User,
) -> Result<(), ServiceError> {
    match repo::users::find_by_id(conn, actor.id).await? {
        Some(fresh) if fresh.disabled_at.is_none() => access::require_admin(&fresh),
        _ => Err(ServiceError::NotFound),
    }
}

/// The account `user_id`, or `NotFound`.
async fn target(conn: impl SqliteExecutor<'_>, user_id: i64) -> Result<User, ServiceError> {
    repo::users::find_by_id(conn, user_id)
        .await?
        .ok_or(ServiceError::NotFound)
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
fn is_live(link: &AccountLink, now: Timestamp) -> bool {
    link.used_at.is_none()
        && link.revoked_at.is_none()
        && link
            .expires_at
            .parse::<Timestamp>()
            .is_ok_and(|expires| expires > now)
}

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

/// Store a new link made by `actor`, live until `expires`; `invite` is
/// the address and role of an invite.
async fn insert_link(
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

/// The display name of the administrator who made `link`, while that
/// account exists.
async fn made_by(db: &Db, link: &AccountLink) -> Result<Option<String>, ServiceError> {
    Ok(match link.created_by {
        Some(id) => repo::users::find_by_id(&db.read, id)
            .await?
            .map(|u| u.display_name),
        None => None,
    })
}

async fn invite_page(db: &Db, link: AccountLink) -> Result<OpenLink, ServiceError> {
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
async fn active_user(conn: impl SqliteExecutor<'_>, id: Option<i64>) -> Result<User, ServiceError> {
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
        google_accounts::audit_refusal(&db.write, None, "invite", code).await?;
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
        expires_at: now.as_second() + preview::INVITE_SETUP_TTL_SECS,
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

/// Delete used, revoked or expired links made more than [`LINK_KEEP`]
/// before `now`; returns how many. Run hourly by the maintenance job.
pub async fn purge_links(db: &Db, now: Timestamp) -> Result<u64, ServiceError> {
    let cutoff = db::timestamp(now - LINK_KEEP);
    Ok(repo::account_links::purge_older_than(&db.write, &cutoff).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    use crate::db::{test_db, timestamp};
    use crate::services::auth;
    use crate::services::senders::BoxFuture;
    use std::sync::Mutex;

    const PW: &str = "correct horse battery staple";
    const NEW_PW: &str = "another long passphrase";

    fn hours(n: i64) -> jiff::SignedDuration {
        jiff::SignedDuration::from_hours(n)
    }

    fn secs(n: i64) -> jiff::SignedDuration {
        jiff::SignedDuration::from_secs(n)
    }

    async fn reload(db: &Db, id: i64) -> User {
        repo::users::find_by_id(&db.read, id)
            .await
            .unwrap()
            .unwrap()
    }

    /// The first administrator, made by setup (with a password).
    async fn root(db: &Db) -> User {
        let s = auth::setup_admin(db, "root", "Root", PW, "Blog")
            .await
            .unwrap();
        reload(db, s.user_id).await
    }

    /// Another account with `role` (no usable password).
    async fn member(db: &Db, name: &str, role: &str) -> User {
        let id = repo::users::insert_with_role(&db.write, name, name, "x", role)
            .await
            .unwrap();
        reload(db, id).await
    }

    async fn add_session(db: &Db, user_id: i64, tag: &str) {
        repo::sessions::insert(&db.write, &tokens::sha256_hex(tag), user_id)
            .await
            .unwrap();
    }

    async fn sessions_of(db: &Db, user_id: i64) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(&db.read)
            .await
            .unwrap()
    }

    async fn audit(db: &Db, action: &str) -> Vec<String> {
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = ? ORDER BY id")
            .bind(action)
            .fetch_all(&db.read)
            .await
            .unwrap()
    }

    fn is_conflict(result: &Result<(), ServiceError>, code: &str) -> bool {
        matches!(result, Err(ServiceError::Conflict(c)) if *c == code)
    }

    /// Step 1 of accepting invite `link_id` with a Google account of `email`.
    async fn setup_for(db: &Db, link_id: i64, email: &str, now: Timestamp) -> InviteSetup {
        let claims = IdClaims {
            sub: format!("sub-{link_id}"),
            email: email.to_string(),
            name: None,
        };
        check_invite_google(db, link_id, &claims, now)
            .await
            .unwrap()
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
