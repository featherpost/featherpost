//! Sign-in identities linked to accounts (Google). The provider's `subject`
//! identifies the person; `email` is only the last address seen.

use std::collections::HashMap;

use sqlx::SqliteExecutor;

/// One linked identity.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Identity {
    pub id: i64,
    pub user_id: i64,
    pub subject: String,
    pub email: String,
    pub created_at: String,
    pub last_login_at: Option<String>,
}

const COLUMNS: &str = "id, user_id, subject, email, created_at, last_login_at";

/// The identity with this provider subject.
pub async fn find_by_subject(
    db: impl SqliteExecutor<'_>,
    provider: &str,
    subject: &str,
) -> anyhow::Result<Option<Identity>> {
    let sql = format!("SELECT {COLUMNS} FROM user_identities WHERE provider = ? AND subject = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(provider)
        .bind(subject)
        .fetch_optional(db)
        .await?)
}

/// The identity this account has with the provider, if any.
pub async fn find_for_user(
    db: impl SqliteExecutor<'_>,
    user_id: i64,
    provider: &str,
) -> anyhow::Result<Option<Identity>> {
    let sql = format!("SELECT {COLUMNS} FROM user_identities WHERE user_id = ? AND provider = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(user_id)
        .bind(provider)
        .fetch_optional(db)
        .await?)
}

/// Whether an account is linked to an identity of the provider with this
/// last seen address (compared case-insensitively).
pub async fn email_linked(
    db: impl SqliteExecutor<'_>,
    provider: &str,
    email: &str,
) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_identities \
         WHERE provider = ? AND lower(email) = lower(?))",
    )
    .bind(provider)
    .bind(email)
    .fetch_one(db)
    .await?)
}

/// Link an identity to an account; returns its ID. Fails when the subject is
/// linked already or the account has an identity with this provider.
pub async fn insert(
    db: impl SqliteExecutor<'_>,
    user_id: i64,
    provider: &str,
    subject: &str,
    email: &str,
) -> anyhow::Result<i64> {
    let done = sqlx::query(
        "INSERT INTO user_identities (user_id, provider, subject, email) VALUES (?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(provider)
    .bind(subject)
    .bind(email)
    .execute(db)
    .await?;
    Ok(done.last_insert_rowid())
}

/// Unlink the account's identity with the provider; returns whether one existed.
pub async fn delete_for_user(
    db: impl SqliteExecutor<'_>,
    user_id: i64,
    provider: &str,
) -> anyhow::Result<bool> {
    let done = sqlx::query("DELETE FROM user_identities WHERE user_id = ? AND provider = ?")
        .bind(user_id)
        .bind(provider)
        .execute(db)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Record a sign-in at `at` and refresh the last seen address. Only a changed
/// address counts as a content change for backups; `last_login_at` does not.
pub async fn touch_login(
    db: impl SqliteExecutor<'_>,
    id: i64,
    email: &str,
    at: &str,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE user_identities SET last_login_at = ?, email = ? WHERE id = ?")
        .bind(at)
        .bind(email)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// The Google address of every linked account, by user ID (Members screen).
pub async fn emails_for_users(db: impl SqliteExecutor<'_>) -> anyhow::Result<HashMap<i64, String>> {
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT user_id, email FROM user_identities WHERE provider = 'google'")
            .fetch_all(db)
            .await?;
    Ok(rows.into_iter().collect())
}
