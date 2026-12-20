//! First-run setup, sign-in and sessions.

use serde_json::json;

use crate::db::Db;
use crate::repo::{self, users::User};
use crate::security::{passwords, tokens};
use crate::services::ServiceError;

/// A freshly created session. `token` goes into the cookie; only its hash is stored.
pub struct NewSession {
    pub token: String,
    pub user_id: i64,
}

/// Without the token: a log line must not carry a working session.
impl std::fmt::Debug for NewSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewSession")
            .field("token", &"<hidden>")
            .field("user_id", &self.user_id)
            .finish()
    }
}

/// True while no account exists (first run).
pub async fn needs_setup(db: &Db) -> Result<bool, ServiceError> {
    Ok(repo::users::count(&db.read).await? == 0)
}

/// Create the first administrator, set the site title and sign them in.
pub async fn setup_admin(
    db: &Db,
    username: &str,
    display_name: &str,
    password: &str,
    site_title: &str,
) -> Result<NewSession, ServiceError> {
    let username = valid_username(username)?;
    let display_name = valid_text(display_name, 80, "error.display_name")?;
    let site_title = valid_text(site_title, 120, "error.site_title")?;
    passwords::check_policy(password).map_err(ServiceError::Password)?;
    let hash = passwords::hash(password.to_string()).await?;

    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    if repo::users::count(&mut *tx).await? > 0 {
        return Err(ServiceError::AlreadySetUp);
    }
    let user_id = repo::users::insert(&mut *tx, username, display_name, Some(&hash)).await?;
    repo::settings::set(&mut *tx, "site_title", site_title).await?;
    repo::audit::insert(&mut *tx, Some(user_id), "setup.completed", None, &json!({})).await?;
    let token = tokens::random_hex();
    repo::sessions::insert(&mut *tx, &tokens::sha256_hex(&token), user_id).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(NewSession { token, user_id })
}

/// Check account name and password and open a new session (replacing `old_token`'s).
pub async fn sign_in(
    db: &Db,
    username: &str,
    password: &str,
    old_token: Option<&str>,
) -> Result<NewSession, ServiceError> {
    let user = repo::users::find_by_username(&db.read, username.trim()).await?;
    let hash = user.as_ref().and_then(|u| u.password_hash.clone());
    let password_ok = passwords::verify(password.to_string(), hash).await?;

    let failure = match &user {
        None => Some("unknown_user"),
        Some(u) if u.disabled_at.is_some() => Some("disabled"),
        Some(_) if !password_ok => Some("wrong_password"),
        Some(_) => None,
    };
    let user_id = user.as_ref().map(|u| u.id);
    if let Some(reason) = failure {
        repo::audit::insert(
            &db.write,
            user_id,
            "auth.login_failed",
            None,
            &json!({ "reason": reason }),
        )
        .await?;
        return Err(ServiceError::InvalidCredentials);
    }
    let user_id = user_id.ok_or_else(|| anyhow::anyhow!("user vanished during sign-in"))?;

    let now = jiff::Timestamp::now();
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let session = start_session(&mut tx, user_id, old_token, now).await?;
    repo::audit::insert(
        &mut *tx,
        Some(user_id),
        "auth.login_succeeded",
        None,
        &json!({}),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(session)
}

/// A write transaction.
pub(crate) type Tx = sqlx::Transaction<'static, sqlx::Sqlite>;

/// The session part of every sign-in: end `old_token`'s session, purge the
/// expired ones, open a new session for `user_id` and record the sign-in
/// time. The caller audits and commits.
pub(crate) async fn start_session(
    tx: &mut Tx,
    user_id: i64,
    old_token: Option<&str>,
    now: jiff::Timestamp,
) -> anyhow::Result<NewSession> {
    let token = tokens::random_hex();
    if let Some(old) = old_token {
        repo::sessions::delete(&mut **tx, &tokens::sha256_hex(old)).await?;
    }
    let now = crate::db::timestamp(now);
    repo::sessions::delete_expired(&mut **tx, &now).await?;
    repo::sessions::insert(&mut **tx, &tokens::sha256_hex(&token), user_id).await?;
    repo::users::set_last_login(&mut **tx, user_id, &now).await?;
    Ok(NewSession { token, user_id })
}

/// How long sign-in failures stay in the audit log: they are most of its
/// rows (one per wrong password) and only matter for recent attacks.
pub const AUDIT_FAILED_KEEP: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 90);

/// How long every other audit row stays: six months.
pub const AUDIT_KEEP: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 183);

/// Delete sign-in failures older than [`AUDIT_FAILED_KEEP`] and other
/// audit rows older than [`AUDIT_KEEP`]; returns how many.
pub async fn purge_old_audit(db: &Db, now: jiff::Timestamp) -> Result<u64, ServiceError> {
    Ok(repo::audit::delete_old(
        &db.write,
        "auth.login_failed",
        &crate::db::timestamp(now - AUDIT_FAILED_KEEP),
        &crate::db::timestamp(now - AUDIT_KEEP),
    )
    .await?)
}

/// Delete the sessions that are expired or idle at `now`; returns how many.
pub async fn purge_expired_sessions(db: &Db, now: jiff::Timestamp) -> Result<u64, ServiceError> {
    Ok(repo::sessions::delete_expired(&db.write, &crate::db::timestamp(now)).await?)
}

/// How long a request waits for the write connection to reset its
/// session's idle timer before it goes on without.
const TOUCH_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The signed-in user of a session cookie value, if the session is valid.
/// Resets the session's idle timer when it is due (every 5 minutes).
///
/// The check reads only; the write connection is asked for only when the
/// reset is due, and for at most [`TOUCH_WAIT`]. During a long write (a
/// backup's snapshot, an import, a vacuum) the admin keeps working: the
/// reset is skipped and done by a later request, well within the 7 days.
pub async fn current_user(db: &Db, token: &str) -> Result<Option<User>, ServiceError> {
    let id_hash = tokens::sha256_hex(token);
    let Some((user_id, due)) = repo::sessions::find_valid_due(&db.read, &id_hash).await? else {
        return Ok(None);
    };
    if due {
        match tokio::time::timeout(TOUCH_WAIT, repo::sessions::touch(&db.write, &id_hash)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::warn!(error = %format!("{err:#}"), "session not touched"),
            Err(_) => tracing::debug!("session not touched: the database is busy writing"),
        }
    }
    user_of(db, user_id).await
}

/// Like [`current_user`] but read-only: the idle timer stays as it is. For
/// pages that only show who is signed in, such as error pages.
pub async fn peek_user(db: &Db, token: &str) -> Result<Option<User>, ServiceError> {
    let id_hash = tokens::sha256_hex(token);
    let Some(user_id) = repo::sessions::find_valid(&db.read, &id_hash).await? else {
        return Ok(None);
    };
    user_of(db, user_id).await
}

/// The account of a valid session, unless it is disabled.
async fn user_of(db: &Db, user_id: i64) -> Result<Option<User>, ServiceError> {
    Ok(repo::users::find_by_id(&db.read, user_id)
        .await?
        .filter(|u| u.disabled_at.is_none()))
}

/// End a session.
pub async fn sign_out(db: &Db, token: &str, user_id: i64) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::sessions::delete(&mut *tx, &tokens::sha256_hex(token)).await?;
    repo::audit::insert(&mut *tx, Some(user_id), "auth.logout", None, &json!({})).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Sign out every other device of the user; returns how many sessions ended.
pub async fn revoke_other_sessions(
    db: &Db,
    user_id: i64,
    keep_token: &str,
) -> Result<u64, ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let keep = tokens::sha256_hex(keep_token);
    let count = repo::sessions::delete_for_user_except(&mut *tx, user_id, Some(&keep)).await?;
    repo::audit::insert(
        &mut *tx,
        Some(user_id),
        "account.sessions_revoked",
        None,
        &json!({ "count": count }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(count)
}

/// Longest account name, in characters.
pub(crate) const USERNAME_MAX: usize = 64;

/// An account name: 3 to 64 ASCII letters, digits and `. _ - @`, trimmed.
/// An email address fits, so accounts made before names existed keep theirs.
pub(crate) fn valid_username(name: &str) -> Result<&str, ServiceError> {
    let name = name.trim();
    let ok = (3..=USERNAME_MAX).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'));
    if ok {
        Ok(name)
    } else {
        Err(ServiceError::InvalidInput("error.username"))
    }
}

pub(crate) fn valid_text<'a>(
    text: &'a str,
    max_chars: usize,
    key: &'static str,
) -> Result<&'a str, ServiceError> {
    let text = text.trim();
    let len = text.chars().count();
    if (1..=max_chars).contains(&len) {
        Ok(text)
    } else {
        Err(ServiceError::InvalidInput(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::security::passwords::PasswordProblem;

    const PW: &str = "correct horse battery staple";

    async fn audit_rows(db: &Db) -> Vec<(String, String)> {
        sqlx::query_as("SELECT action, detail FROM audit_log ORDER BY id")
            .fetch_all(&db.read)
            .await
            .unwrap()
    }

    async fn admin(db: &Db) -> NewSession {
        setup_admin(db, "admin@example.com", "Admin", PW, "Blog")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn setup_creates_admin_and_session() {
        let (_dir, db) = test_db().await;
        assert!(needs_setup(&db).await.unwrap());
        let session = admin(&db).await;
        assert!(!needs_setup(&db).await.unwrap());
        let user = current_user(&db, &session.token).await.unwrap().unwrap();
        assert_eq!(user.username, "admin@example.com");
        assert_eq!(
            crate::services::settings::site_title(&db).await.unwrap(),
            "Blog"
        );
        let actions: Vec<_> = audit_rows(&db).await.into_iter().map(|r| r.0).collect();
        assert_eq!(actions, ["setup.completed"]);
    }

    #[test]
    fn usernames_take_letters_digits_and_dot_underscore_dash_at() {
        for ok in [
            "kei",
            "kei.bui",
            "kei_bui-2",
            "a@b.test",
            " Kei ",
            &"a".repeat(64),
        ] {
            assert_eq!(valid_username(ok).unwrap(), ok.trim(), "{ok}");
        }
    }

    #[tokio::test]
    async fn setup_twice_fails() {
        let (_dir, db) = test_db().await;
        admin(&db).await;
        let again = setup_admin(&db, "other@example.com", "O", PW, "Blog").await;
        assert!(matches!(again, Err(ServiceError::AlreadySetUp)));
        assert_eq!(crate::repo::users::count(&db.read).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn setup_validates_input() {
        let (_dir, db) = test_db().await;
        let weak = setup_admin(&db, "a@b.test", "A", "short", "Blog").await;
        assert!(matches!(
            weak,
            Err(ServiceError::Password(PasswordProblem::TooShort))
        ));
        for (username, name, title, key) in [
            ("ab", "A", "Blog", "error.username"),
            ("kei bui", "A", "Blog", "error.username"),
            ("bùi", "A", "Blog", "error.username"),
            (&"a".repeat(65), "A", "Blog", "error.username"),
            ("a@b.test", "  ", "Blog", "error.display_name"),
            ("a@b.test", "A", "", "error.site_title"),
        ] {
            let result = setup_admin(&db, username, name, PW, title).await;
            assert!(
                matches!(result, Err(ServiceError::InvalidInput(k)) if k == key),
                "{username} {name} {title}"
            );
        }
        assert!(needs_setup(&db).await.unwrap());
    }

    #[tokio::test]
    async fn sign_in_ok_and_wrong() {
        let (_dir, db) = test_db().await;
        admin(&db).await;
        let session = sign_in(&db, "ADMIN@example.com", PW, None).await.unwrap();
        assert!(current_user(&db, &session.token).await.unwrap().is_some());
        let wrong = sign_in(&db, "admin@example.com", "wrong password here", None).await;
        assert!(matches!(wrong, Err(ServiceError::InvalidCredentials)));
        let unknown = sign_in(&db, "nobody@example.com", PW, None).await;
        assert!(matches!(unknown, Err(ServiceError::InvalidCredentials)));
        let rows = audit_rows(&db).await;
        assert!(
            rows.iter()
                .any(|(a, d)| a == "auth.login_failed" && d.contains("wrong_password"))
        );
        assert!(
            rows.iter()
                .any(|(a, d)| a == "auth.login_failed" && d.contains("unknown_user"))
        );
        assert!(rows.iter().any(|(a, _)| a == "auth.login_succeeded"));
        assert!(
            rows.iter()
                .all(|(_, d)| !d.contains("horse") && !d.contains("wrong password"))
        );
    }

    #[tokio::test]
    async fn sign_in_replaces_old_session() {
        let (_dir, db) = test_db().await;
        let first = admin(&db).await;
        let second = sign_in(&db, "admin@example.com", PW, Some(&first.token))
            .await
            .unwrap();
        assert!(current_user(&db, &first.token).await.unwrap().is_none());
        assert!(current_user(&db, &second.token).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn disabled_user_cannot_sign_in_or_use_session() {
        let (_dir, db) = test_db().await;
        let session = admin(&db).await;
        sqlx::query("UPDATE users SET disabled_at = '2026-01-01T00:00:00.000Z'")
            .execute(&db.write)
            .await
            .unwrap();
        assert!(current_user(&db, &session.token).await.unwrap().is_none());
        let again = sign_in(&db, "admin@example.com", PW, None).await;
        assert!(matches!(again, Err(ServiceError::InvalidCredentials)));
    }

    #[tokio::test]
    async fn sign_out_deletes_row() {
        let (_dir, db) = test_db().await;
        let session = admin(&db).await;
        sign_out(&db, &session.token, session.user_id)
            .await
            .unwrap();
        assert!(current_user(&db, &session.token).await.unwrap().is_none());
        assert!(
            audit_rows(&db)
                .await
                .iter()
                .any(|(a, _)| a == "auth.logout")
        );
    }

    #[tokio::test]
    async fn revoke_other_sessions_keeps_current() {
        let (_dir, db) = test_db().await;
        let a = admin(&db).await;
        let b = sign_in(&db, "admin@example.com", PW, None).await.unwrap();
        assert_eq!(
            revoke_other_sessions(&db, a.user_id, &a.token)
                .await
                .unwrap(),
            1
        );
        assert!(current_user(&db, &a.token).await.unwrap().is_some());
        assert!(current_user(&db, &b.token).await.unwrap().is_none());
    }
}
