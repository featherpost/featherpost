//! Account changes: account name, password, preferences, CLI recovery.

use serde_json::json;

use crate::db::Db;
use crate::repo;
use crate::security::{passwords, tokens};
use crate::services::ServiceError;
use crate::services::auth::{valid_text, valid_username};

/// An account, as handlers see it.
pub use crate::repo::users::User;

/// Rename the account after checking its password. The new name must not
/// belong to another account, ignoring case.
pub async fn change_username(
    db: &Db,
    user_id: i64,
    current_password: &str,
    new_name: &str,
) -> Result<(), ServiceError> {
    let user = repo::users::find_by_id(&db.read, user_id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    if !passwords::verify(current_password.to_string(), user.password_hash).await? {
        repo::audit::insert(
            &db.write,
            Some(user_id),
            "account.username_change_failed",
            None,
            &json!({}),
        )
        .await?;
        return Err(ServiceError::InvalidCredentials);
    }
    let new_name = valid_username(new_name)?;

    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    if let Some(other) = repo::users::find_by_username(&mut *tx, new_name).await?
        && other.id != user_id
    {
        return Err(ServiceError::InvalidInput("error.username_taken"));
    }
    repo::users::set_username(&mut *tx, user_id, new_name).await?;
    repo::audit::insert(
        &mut *tx,
        Some(user_id),
        "account.username_changed",
        None,
        &json!({}),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Change the password; every other session of the user is signed out.
pub async fn change_password(
    db: &Db,
    user_id: i64,
    current: &str,
    new: &str,
    confirm: &str,
    keep_token: &str,
) -> Result<(), ServiceError> {
    let user = repo::users::find_by_id(&db.read, user_id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    if !passwords::verify(current.to_string(), user.password_hash).await? {
        repo::audit::insert(
            &db.write,
            Some(user_id),
            "account.password_change_failed",
            None,
            &json!({}),
        )
        .await?;
        return Err(ServiceError::InvalidCredentials);
    }
    if new != confirm {
        return Err(ServiceError::PasswordMismatch);
    }
    passwords::check_policy(new).map_err(ServiceError::Password)?;
    let hash = passwords::hash(new.to_string()).await?;

    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::users::set_password(&mut *tx, user_id, &hash).await?;
    let keep = tokens::sha256_hex(keep_token);
    let ended = repo::sessions::delete_for_user_except(&mut *tx, user_id, Some(&keep)).await?;
    repo::audit::insert(
        &mut *tx,
        Some(user_id),
        "account.password_changed",
        None,
        &json!({ "sessions_ended": ended }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Check the account's password before a sensitive step (downloading a
/// full copy, linking or unlinking Google): `InvalidCredentials` on a
/// mismatch, audited as `failed_action`.
pub async fn verify_password(
    db: &Db,
    user_id: i64,
    password: &str,
    failed_action: &str,
) -> Result<(), ServiceError> {
    let user = repo::users::find_by_id(&db.read, user_id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    if passwords::verify(password.to_string(), user.password_hash).await? {
        return Ok(());
    }
    repo::audit::insert(&db.write, Some(user_id), failed_action, None, &json!({})).await?;
    Err(ServiceError::InvalidCredentials)
}

/// Store the admin language (`None` = follow the browser) and colour mode.
pub async fn set_preferences(
    db: &Db,
    user_id: i64,
    locale: Option<&str>,
    color_mode: &str,
) -> Result<(), ServiceError> {
    let locale_ok = locale.is_none_or(|l| matches!(l, "en" | "vi"));
    let mode_ok = matches!(color_mode, "light" | "dark" | "system");
    if !locale_ok || !mode_ok {
        return Err(ServiceError::InvalidInput("error.preferences"));
    }
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::users::set_preferences(&mut *tx, user_id, locale, color_mode).await?;
    repo::audit::insert(
        &mut *tx,
        Some(user_id),
        "account.preferences_changed",
        None,
        &json!({ "locale": locale, "color_mode": color_mode }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// What `create-admin` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminOutcome {
    /// The first account, an administrator.
    Created,
    /// An existing account's password was reset and its sessions ended.
    /// Its role and lock stay as they were (an administrator changes them
    /// in Members; one active administrator always remains): `role` and
    /// `disabled` say what the account still is.
    Reset { role: String, disabled: bool },
}

/// For the `create-admin` CLI: create the account, or reset its password
/// and sign out all its sessions.
pub async fn create_or_reset_admin(
    db: &Db,
    username: &str,
    display_name: &str,
    password: &str,
) -> Result<AdminOutcome, ServiceError> {
    let username = valid_username(username)?;
    let display_name = valid_text(display_name, 80, "error.display_name")?;
    passwords::check_policy(password).map_err(ServiceError::Password)?;
    let hash = passwords::hash(password.to_string()).await?;

    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let created = match repo::users::find_by_username(&mut *tx, username).await? {
        Some(user) => {
            repo::users::set_password(&mut *tx, user.id, &hash).await?;
            repo::sessions::delete_for_user_except(&mut *tx, user.id, None).await?;
            repo::audit::insert(
                &mut *tx,
                None,
                "cli.password_reset",
                Some(&user.id.to_string()),
                &json!({}),
            )
            .await?;
            AdminOutcome::Reset {
                role: user.role.clone(),
                disabled: user.disabled_at.is_some(),
            }
        }
        None => {
            // A mistyped name must not quietly create a second account;
            // more people join through invite links (Thành viên screen).
            if let Some(existing) = repo::users::first_username(&mut *tx).await? {
                return Err(ServiceError::OtherAdminExists(existing));
            }
            let id = repo::users::insert(&mut *tx, username, display_name, Some(&hash)).await?;
            repo::audit::insert(
                &mut *tx,
                None,
                "cli.admin_created",
                Some(&id.to_string()),
                &json!({}),
            )
            .await?;
            AdminOutcome::Created
        }
    };
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::services::auth;

    const PW: &str = "correct horse battery staple";
    const NEW: &str = "another long passphrase";

    #[tokio::test]
    async fn change_password_signs_out_others() {
        let (_dir, db) = test_db().await;
        let a = auth::setup_admin(&db, "a@b.test", "A", PW, "Blog")
            .await
            .unwrap();
        let b = auth::sign_in(&db, "a@b.test", PW, None).await.unwrap();
        let wrong = change_password(&db, a.user_id, "not the password", NEW, NEW, &a.token).await;
        assert!(matches!(wrong, Err(ServiceError::InvalidCredentials)));
        let mismatch =
            change_password(&db, a.user_id, PW, NEW, "something else entirely", &a.token).await;
        assert!(matches!(mismatch, Err(ServiceError::PasswordMismatch)));
        let weak = change_password(&db, a.user_id, PW, "short", "short", &a.token).await;
        assert!(matches!(weak, Err(ServiceError::Password(_))));
        change_password(&db, a.user_id, PW, NEW, NEW, &a.token)
            .await
            .unwrap();
        assert!(auth::current_user(&db, &a.token).await.unwrap().is_some());
        assert!(auth::current_user(&db, &b.token).await.unwrap().is_none());
        assert!(auth::sign_in(&db, "a@b.test", NEW, None).await.is_ok());
    }

    #[tokio::test]
    async fn verify_password_checks_and_audits_a_miss() {
        let (_dir, db) = test_db().await;
        let a = auth::setup_admin(&db, "a@b.test", "A", PW, "Blog")
            .await
            .unwrap();
        let action = "account.export_password_failed";
        verify_password(&db, a.user_id, PW, action).await.unwrap();
        let wrong = verify_password(&db, a.user_id, "not the password", action).await;
        assert!(matches!(wrong, Err(ServiceError::InvalidCredentials)));
        let failed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE action = 'account.export_password_failed'",
        )
        .fetch_one(&db.read)
        .await
        .unwrap();
        assert_eq!(failed, 1);
    }

    #[tokio::test]
    async fn change_username_checks_password_rules_and_duplicates() {
        let (_dir, db) = test_db().await;
        let a = auth::setup_admin(&db, "a@b.test", "A", PW, "Blog")
            .await
            .unwrap();
        crate::repo::users::insert(&db.write, "taken", "T", None)
            .await
            .unwrap();
        let wrong = change_username(&db, a.user_id, "not the password", "kei").await;
        assert!(matches!(wrong, Err(ServiceError::InvalidCredentials)));
        let bad = change_username(&db, a.user_id, PW, "kei bui").await;
        assert!(matches!(
            bad,
            Err(ServiceError::InvalidInput("error.username"))
        ));
        let dup = change_username(&db, a.user_id, PW, "TAKEN").await;
        assert!(matches!(
            dup,
            Err(ServiceError::InvalidInput("error.username_taken"))
        ));
        // Changing only the case of one's own name is allowed.
        change_username(&db, a.user_id, PW, "A@B.test")
            .await
            .unwrap();
        change_username(&db, a.user_id, PW, " kei.bui ")
            .await
            .unwrap();
        assert!(auth::sign_in(&db, "a@b.test", PW, None).await.is_err());
        let s = auth::sign_in(&db, "Kei.Bui", PW, None).await.unwrap();
        assert_eq!(s.user_id, a.user_id);
    }

    #[tokio::test]
    async fn wrong_current_password_is_audited() {
        let (_dir, db) = test_db().await;
        let a = auth::setup_admin(&db, "a@b.test", "A", PW, "Blog")
            .await
            .unwrap();
        let _ = change_password(&db, a.user_id, "not the password", NEW, NEW, &a.token).await;
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT action, detail FROM audit_log")
            .fetch_all(&db.read)
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|(a, _)| a == "account.password_change_failed")
        );
        assert!(rows.iter().all(|(_, d)| !d.contains("not the password")));
    }

    #[tokio::test]
    async fn create_admin_refuses_a_second_account() {
        let (_dir, db) = test_db().await;
        create_or_reset_admin(&db, "a@b.test", "A", PW)
            .await
            .unwrap();
        let typo = create_or_reset_admin(&db, "a@b.tset", "A", NEW).await;
        assert!(matches!(typo, Err(ServiceError::OtherAdminExists(ref e)) if e == "a@b.test"));
        assert_eq!(crate::repo::users::count(&db.read).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn create_admin_cli_still_refuses_second_account() {
        let (_dir, db) = test_db().await;
        create_or_reset_admin(&db, "root", "Root", PW)
            .await
            .unwrap();
        crate::repo::users::insert_with_role(&db.write, "lan", "Lan", "x", "author")
            .await
            .unwrap();
        let typo = create_or_reset_admin(&db, "roots", "Root", NEW).await;
        assert!(matches!(typo, Err(ServiceError::OtherAdminExists(ref e)) if e == "root"));
        assert_eq!(crate::repo::users::count(&db.read).await.unwrap(), 2);
        // An existing account of any role can still have its password
        // reset; the outcome says it is still an author.
        assert_eq!(
            create_or_reset_admin(&db, "lan", "Lan", NEW).await.unwrap(),
            AdminOutcome::Reset {
                role: "author".into(),
                disabled: false
            }
        );
        let lan = crate::repo::users::find_by_username(&db.read, "lan")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lan.role, "author");
        assert!(auth::sign_in(&db, "lan", NEW, None).await.is_ok());
    }

    #[tokio::test]
    async fn preferences_validated() {
        let (_dir, db) = test_db().await;
        let a = auth::setup_admin(&db, "a@b.test", "A", PW, "Blog")
            .await
            .unwrap();
        set_preferences(&db, a.user_id, Some("vi"), "dark")
            .await
            .unwrap();
        let user = crate::repo::users::find_by_id(&db.read, a.user_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (user.locale.as_deref(), user.color_mode.as_str()),
            (Some("vi"), "dark")
        );
        for (locale, mode) in [(Some("fr"), "dark"), (None, "blue")] {
            let bad = set_preferences(&db, a.user_id, locale, mode).await;
            assert!(matches!(
                bad,
                Err(ServiceError::InvalidInput("error.preferences"))
            ));
        }
    }

    #[tokio::test]
    async fn create_or_reset_admin_resets_existing() {
        let (_dir, db) = test_db().await;
        assert_eq!(
            create_or_reset_admin(&db, "a@b.test", "A", PW)
                .await
                .unwrap(),
            AdminOutcome::Created
        );
        let s = auth::sign_in(&db, "a@b.test", PW, None).await.unwrap();
        assert_eq!(
            create_or_reset_admin(&db, "A@B.test", "A", NEW)
                .await
                .unwrap(),
            AdminOutcome::Reset {
                role: "admin".into(),
                disabled: false
            }
        );
        assert!(auth::current_user(&db, &s.token).await.unwrap().is_none());
        assert!(auth::sign_in(&db, "a@b.test", NEW, None).await.is_ok());
        assert!(matches!(
            create_or_reset_admin(&db, "a@b.test", "A", "short").await,
            Err(ServiceError::Password(_))
        ));
    }
}
