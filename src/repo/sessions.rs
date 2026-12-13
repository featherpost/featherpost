//! Sign-in sessions. Only the SHA-256 of the cookie value is stored.

use sqlx::SqliteExecutor;

/// Store a new session; it expires 30 days from now at the latest.
pub async fn insert(
    db: impl SqliteExecutor<'_>,
    id_hash: &str,
    user_id: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO sessions (id, user_id, expires_at) \
         VALUES (?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+30 days'))",
    )
    .bind(id_hash)
    .bind(user_id)
    .execute(db)
    .await?;
    Ok(())
}

/// The user of a session that is neither expired nor idle for 7 days.
pub async fn find_valid(db: impl SqliteExecutor<'_>, id_hash: &str) -> anyhow::Result<Option<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT user_id FROM sessions WHERE id = ? \
         AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         AND last_seen_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-7 days')",
    )
    .bind(id_hash)
    .fetch_optional(db)
    .await?)
}

/// Like [`find_valid`], with whether the idle timer is due for a reset
/// (last reset 5 minutes ago or more), so the caller asks for the write
/// connection only then.
pub async fn find_valid_due(
    db: impl SqliteExecutor<'_>,
    id_hash: &str,
) -> anyhow::Result<Option<(i64, bool)>> {
    Ok(sqlx::query_as(
        "SELECT user_id, \
         last_seen_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-5 minutes') \
         FROM sessions WHERE id = ? \
         AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         AND last_seen_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-7 days')",
    )
    .bind(id_hash)
    .fetch_optional(db)
    .await?)
}

/// Reset the idle timer; skipped when it was reset less than 5 minutes ago.
pub async fn touch(db: impl SqliteExecutor<'_>, id_hash: &str) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE sessions SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         WHERE id = ? AND last_seen_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-5 minutes')",
    )
    .bind(id_hash)
    .execute(db)
    .await?;
    Ok(())
}

/// Delete one session.
pub async fn delete(db: impl SqliteExecutor<'_>, id_hash: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM sessions WHERE id = ?")
        .bind(id_hash)
        .execute(db)
        .await?;
    Ok(())
}

/// Delete every session of a user except `keep`; returns how many were deleted.
pub async fn delete_for_user_except(
    db: impl SqliteExecutor<'_>,
    user_id: i64,
    keep: Option<&str>,
) -> anyhow::Result<u64> {
    let done = sqlx::query("DELETE FROM sessions WHERE user_id = ? AND id IS NOT ?")
        .bind(user_id)
        .bind(keep)
        .execute(db)
        .await?;
    Ok(done.rows_affected())
}

/// Delete sessions expired at `now` (stored timestamp format) and those idle
/// for 7 days; returns how many were deleted.
pub async fn delete_expired(db: impl SqliteExecutor<'_>, now: &str) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "DELETE FROM sessions WHERE expires_at <= ?1 \
         OR last_seen_at <= strftime('%Y-%m-%dT%H:%M:%fZ', ?1, '-7 days')",
    )
    .bind(now)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::users;

    async fn setup() -> (tempfile::TempDir, crate::db::Db, i64) {
        let (dir, db) = test_db().await;
        let user = users::insert(&db.write, "a@b.test", "A", None)
            .await
            .unwrap();
        (dir, db, user)
    }

    async fn shift(db: &crate::db::Db, column: &str, id: &str, modifier: &str) {
        let sql = format!(
            "UPDATE sessions SET {column} = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', {modifier}) WHERE id = ?"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .execute(&db.write)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn valid_session_found() {
        let (_dir, db, user) = setup().await;
        insert(&db.write, "h1", user).await.unwrap();
        assert_eq!(find_valid(&db.read, "h1").await.unwrap(), Some(user));
        assert_eq!(find_valid(&db.read, "nope").await.unwrap(), None);
    }

    #[tokio::test]
    async fn idle_session_rejected() {
        let (_dir, db, user) = setup().await;
        insert(&db.write, "h1", user).await.unwrap();
        shift(&db, "last_seen_at", "h1", "'-7 days', '-1 minutes'").await;
        assert_eq!(find_valid(&db.read, "h1").await.unwrap(), None);
    }

    #[tokio::test]
    async fn absolute_expiry_rejected() {
        let (_dir, db, user) = setup().await;
        insert(&db.write, "h1", user).await.unwrap();
        shift(&db, "expires_at", "h1", "'-1 minutes'").await;
        assert_eq!(find_valid(&db.read, "h1").await.unwrap(), None);
        let now = crate::db::timestamp(jiff::Timestamp::now());
        assert_eq!(delete_expired(&db.write, &now).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn find_valid_due_says_when_a_reset_is_due() {
        let (_dir, db, user) = setup().await;
        insert(&db.write, "h1", user).await.unwrap();
        assert_eq!(
            find_valid_due(&db.read, "h1").await.unwrap(),
            Some((user, false))
        );
        shift(&db, "last_seen_at", "h1", "'-10 minutes'").await;
        assert_eq!(
            find_valid_due(&db.read, "h1").await.unwrap(),
            Some((user, true))
        );
        assert_eq!(find_valid_due(&db.read, "nope").await.unwrap(), None);
    }

    #[tokio::test]
    async fn touch_skips_recent() {
        let (_dir, db, user) = setup().await;
        insert(&db.write, "h1", user).await.unwrap();
        let seen = |db: crate::db::Db| async move {
            sqlx::query_scalar::<_, String>("SELECT last_seen_at FROM sessions WHERE id = 'h1'")
                .fetch_one(&db.read)
                .await
                .unwrap()
        };
        shift(&db, "last_seen_at", "h1", "'-1 minutes'").await;
        let before = seen(db.clone()).await;
        touch(&db.write, "h1").await.unwrap();
        assert_eq!(seen(db.clone()).await, before);
        shift(&db, "last_seen_at", "h1", "'-10 minutes'").await;
        let before = seen(db.clone()).await;
        touch(&db.write, "h1").await.unwrap();
        assert!(seen(db.clone()).await > before);
    }

    #[tokio::test]
    async fn delete_for_user_except_keeps_one() {
        let (_dir, db, user) = setup().await;
        for h in ["h1", "h2", "h3"] {
            insert(&db.write, h, user).await.unwrap();
        }
        assert_eq!(
            delete_for_user_except(&db.write, user, Some("h2"))
                .await
                .unwrap(),
            2
        );
        assert_eq!(find_valid(&db.read, "h2").await.unwrap(), Some(user));
        assert_eq!(find_valid(&db.read, "h1").await.unwrap(), None);
        delete(&db.write, "h2").await.unwrap();
        assert_eq!(find_valid(&db.read, "h2").await.unwrap(), None);
    }

    #[tokio::test]
    async fn deleting_user_cascades() {
        let (_dir, db, user) = setup().await;
        insert(&db.write, "h1", user).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(user)
            .execute(&db.write)
            .await
            .unwrap();
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
            .fetch_one(&db.read)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
