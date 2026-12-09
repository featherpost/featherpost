//! User accounts.

use sqlx::SqliteExecutor;

/// A user account as stored.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub email: String,
    pub display_name: String,
    pub password_hash: Option<String>,
    pub role: String,
    pub locale: Option<String>,
    pub color_mode: String,
    pub disabled_at: Option<String>,
}

const COLUMNS: &str =
    "id, email, display_name, password_hash, role, locale, color_mode, disabled_at";

/// Number of user accounts.
pub async fn count(db: impl SqliteExecutor<'_>) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(db)
        .await?)
}

/// Email of the oldest account, if any.
pub async fn first_email(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<String>> {
    let email = sqlx::query_scalar("SELECT email FROM users ORDER BY id LIMIT 1")
        .fetch_optional(db)
        .await?;
    Ok(email)
}

/// Find a user by email, ignoring case.
pub async fn find_by_email(
    db: impl SqliteExecutor<'_>,
    email: &str,
) -> anyhow::Result<Option<User>> {
    let sql = format!("SELECT {COLUMNS} FROM users WHERE email = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(email)
        .fetch_optional(db)
        .await?)
}

/// Find a user by ID.
pub async fn find_by_id(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<Option<User>> {
    let sql = format!("SELECT {COLUMNS} FROM users WHERE id = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(db)
        .await?)
}

/// Create a user; returns the new ID.
pub async fn insert(
    db: impl SqliteExecutor<'_>,
    email: &str,
    display_name: &str,
    password_hash: Option<&str>,
) -> anyhow::Result<i64> {
    let done =
        sqlx::query("INSERT INTO users (email, display_name, password_hash) VALUES (?, ?, ?)")
            .bind(email)
            .bind(display_name)
            .bind(password_hash)
            .execute(db)
            .await?;
    Ok(done.last_insert_rowid())
}

/// Replace the password hash.
pub async fn set_password(db: impl SqliteExecutor<'_>, id: i64, hash: &str) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE users SET password_hash = ?, \
         password_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(hash)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Store the admin language (`None` = follow the browser) and colour mode.
pub async fn set_preferences(
    db: impl SqliteExecutor<'_>,
    id: i64,
    locale: Option<&str>,
    color_mode: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE users SET locale = ?, color_mode = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(locale)
    .bind(color_mode)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

    #[tokio::test]
    async fn insert_then_find_is_case_insensitive() {
        let (_dir, db) = test_db().await;
        let id = insert(&db.write, "Admin@Example.com", "Admin", Some("h"))
            .await
            .unwrap();
        let user = find_by_email(&db.read, "admin@example.com")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user.id, id);
        assert_eq!(user.role, "admin");
        assert_eq!(user.color_mode, "system");
        assert!(user.locale.is_none());
        assert_eq!(
            find_by_id(&db.read, id).await.unwrap().unwrap().email,
            "Admin@Example.com"
        );
        assert_eq!(count(&db.read).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn duplicate_email_fails() {
        let (_dir, db) = test_db().await;
        insert(&db.write, "a@b.test", "A", None).await.unwrap();
        assert!(insert(&db.write, "A@B.TEST", "A", None).await.is_err());
    }

    #[tokio::test]
    async fn preferences_round_trip() {
        let (_dir, db) = test_db().await;
        let id = insert(&db.write, "a@b.test", "A", None).await.unwrap();
        set_preferences(&db.write, id, Some("vi"), "dark")
            .await
            .unwrap();
        let user = find_by_id(&db.read, id).await.unwrap().unwrap();
        assert_eq!(user.locale.as_deref(), Some("vi"));
        assert_eq!(user.color_mode, "dark");
        set_password(&db.write, id, "new-hash").await.unwrap();
        let user = find_by_id(&db.read, id).await.unwrap().unwrap();
        assert_eq!(user.password_hash.as_deref(), Some("new-hash"));
    }

    #[tokio::test]
    async fn invalid_color_mode_rejected() {
        let (_dir, db) = test_db().await;
        let id = insert(&db.write, "a@b.test", "A", None).await.unwrap();
        assert!(set_preferences(&db.write, id, None, "blue").await.is_err());
    }
}
