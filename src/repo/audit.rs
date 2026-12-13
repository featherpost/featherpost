//! Audit log of state-changing actions.

use sqlx::SqliteExecutor;

/// Record an action. `detail` must never hold passwords, hashes or tokens.
pub async fn insert(
    db: impl SqliteExecutor<'_>,
    user_id: Option<i64>,
    action: &str,
    target: Option<&str>,
    detail: &serde_json::Value,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO audit_log (user_id, action, target, detail) VALUES (?, ?, ?, ?)")
        .bind(user_id)
        .bind(action)
        .bind(target)
        .bind(detail.to_string())
        .execute(db)
        .await?;
    Ok(())
}

/// Delete the rows of `action` older than `action_cutoff` and every row
/// older than `cutoff` (stored timestamp format); returns how many.
pub async fn delete_old(
    db: impl SqliteExecutor<'_>,
    action: &str,
    action_cutoff: &str,
    cutoff: &str,
) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "DELETE FROM audit_log WHERE created_at < ? OR (action = ? AND created_at < ?)",
    )
    .bind(cutoff)
    .bind(action)
    .bind(action_cutoff)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

    #[tokio::test]
    async fn insert_and_read_back() {
        let (_dir, db) = test_db().await;
        insert(
            &db.write,
            None,
            "auth.login_failed",
            Some("x"),
            &serde_json::json!({"reason": "unknown_user"}),
        )
        .await
        .unwrap();
        let (action, target, detail): (String, Option<String>, String) =
            sqlx::query_as("SELECT action, target, detail FROM audit_log")
                .fetch_one(&db.read)
                .await
                .unwrap();
        assert_eq!(action, "auth.login_failed");
        assert_eq!(target.as_deref(), Some("x"));
        assert_eq!(detail, r#"{"reason":"unknown_user"}"#);
    }
}
