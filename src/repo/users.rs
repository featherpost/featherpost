//! User accounts.

use sqlx::SqliteExecutor;

/// A user account as stored.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub password_hash: Option<String>,
    pub role: String,
    pub locale: Option<String>,
    pub color_mode: String,
    pub disabled_at: Option<String>,
    pub last_login_at: Option<String>,
}

const COLUMNS: &str = "id, username, display_name, password_hash, role, locale, color_mode, \
     disabled_at, last_login_at";

/// Number of user accounts.
pub async fn count(db: impl SqliteExecutor<'_>) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(db)
        .await?)
}

/// Account name of the oldest account, if any.
pub async fn first_username(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<String>> {
    let name = sqlx::query_scalar("SELECT username FROM users ORDER BY id LIMIT 1")
        .fetch_optional(db)
        .await?;
    Ok(name)
}

/// Find a user by account name, ignoring case.
pub async fn find_by_username(
    db: impl SqliteExecutor<'_>,
    username: &str,
) -> anyhow::Result<Option<User>> {
    let sql = format!("SELECT {COLUMNS} FROM users WHERE username = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(username)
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
    username: &str,
    display_name: &str,
    password_hash: Option<&str>,
) -> anyhow::Result<i64> {
    let done =
        sqlx::query("INSERT INTO users (username, display_name, password_hash) VALUES (?, ?, ?)")
            .bind(username)
            .bind(display_name)
            .bind(password_hash)
            .execute(db)
            .await?;
    Ok(done.last_insert_rowid())
}

/// Create a user with a role; returns the new ID.
pub async fn insert_with_role(
    db: impl SqliteExecutor<'_>,
    username: &str,
    display_name: &str,
    password_hash: &str,
    role: &str,
) -> anyhow::Result<i64> {
    let done = sqlx::query(
        "INSERT INTO users (username, display_name, password_hash, role) VALUES (?, ?, ?, ?)",
    )
    .bind(username)
    .bind(display_name)
    .bind(password_hash)
    .bind(role)
    .execute(db)
    .await?;
    Ok(done.last_insert_rowid())
}

/// Every account, oldest first.
pub async fn list_all(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<User>> {
    let sql = format!("SELECT {COLUMNS} FROM users ORDER BY id");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(db)
        .await?)
}

/// When account `id` was made (stored timestamp format) and how many of
/// its posts are out of the trash; `None` for an unknown account.
pub async fn joined_and_post_count(
    db: impl SqliteExecutor<'_>,
    id: i64,
) -> anyhow::Result<Option<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT u.created_at, \
         (SELECT COUNT(*) FROM posts p WHERE p.author_id = u.id AND p.deleted_at IS NULL \
          AND p.placement = 'post') \
         FROM users u WHERE u.id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await?)
}

/// Change the account's role.
pub async fn set_role(db: impl SqliteExecutor<'_>, id: i64, role: &str) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE users SET role = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(role)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Lock (`true`) or unlock (`false`) the account.
pub async fn set_disabled(
    db: impl SqliteExecutor<'_>,
    id: i64,
    disabled: bool,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE users SET disabled_at = CASE WHEN ? THEN strftime('%Y-%m-%dT%H:%M:%fZ', 'now') END, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(disabled)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Administrators that are not locked.
pub async fn count_active_admins(db: impl SqliteExecutor<'_>) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL",
    )
    .fetch_one(db)
    .await?)
}

/// Record a sign-in at `at` (a timestamp from the caller's clock). This is
/// not a content change for the backup counter.
pub async fn set_last_login(db: impl SqliteExecutor<'_>, id: i64, at: &str) -> anyhow::Result<()> {
    sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?")
        .bind(at)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Rename the account.
pub async fn set_username(
    db: impl SqliteExecutor<'_>,
    id: i64,
    username: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE users SET username = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(username)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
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
        let user = find_by_username(&db.read, "admin@example.com")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user.id, id);
        assert_eq!(user.role, "admin");
        assert_eq!(user.color_mode, "system");
        assert!(user.locale.is_none());
        assert_eq!(
            find_by_id(&db.read, id).await.unwrap().unwrap().username,
            "Admin@Example.com"
        );
        assert_eq!(count(&db.read).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn duplicate_username_fails() {
        let (_dir, db) = test_db().await;
        insert(&db.write, "a@b.test", "A", None).await.unwrap();
        assert!(insert(&db.write, "A@B.TEST", "A", None).await.is_err());
    }

    #[tokio::test]
    async fn rename_keeps_names_unique_ignoring_case() {
        let (_dir, db) = test_db().await;
        let id = insert(&db.write, "kei", "K", None).await.unwrap();
        insert(&db.write, "other", "O", None).await.unwrap();
        set_username(&db.write, id, "kei.bui").await.unwrap();
        let user = find_by_username(&db.read, "KEI.BUI")
            .await
            .unwrap()
            .unwrap();
        assert_eq!((user.id, user.username.as_str()), (id, "kei.bui"));
        assert!(find_by_username(&db.read, "kei").await.unwrap().is_none());
        assert!(set_username(&db.write, id, "Other").await.is_err());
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
