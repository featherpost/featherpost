//! Invite and password-reset links. Only the SHA-256 of the token is stored.

use sqlx::SqliteExecutor;

/// One stored link.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct AccountLink {
    pub id: i64,
    /// `invite` or `reset`.
    pub kind: String,
    pub token_hash: String,
    pub user_id: Option<i64>,
    pub display_name: Option<String>,
    pub role: Option<String>,
    pub created_by: Option<i64>,
    pub created_at: String,
    pub expires_at: String,
    pub used_at: Option<String>,
    pub revoked_at: Option<String>,
    /// The Google address an invite is bound to (invites from M17 on).
    pub email: Option<String>,
}

const COLUMNS: &str = "id, kind, token_hash, user_id, display_name, role, created_by, \
     created_at, expires_at, used_at, revoked_at, email";

/// Store a new link; returns its ID. `expires_at` is an RFC 3339 UTC
/// timestamp from the caller's clock.
#[allow(clippy::too_many_arguments)]
pub async fn insert(
    db: impl SqliteExecutor<'_>,
    kind: &str,
    token_hash: &str,
    user_id: Option<i64>,
    display_name: Option<&str>,
    role: Option<&str>,
    created_by: Option<i64>,
    expires_at: &str,
    email: Option<&str>,
) -> anyhow::Result<i64> {
    let done = sqlx::query(
        "INSERT INTO account_links \
         (kind, token_hash, user_id, display_name, role, created_by, expires_at, email) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(kind)
    .bind(token_hash)
    .bind(user_id)
    .bind(display_name)
    .bind(role)
    .bind(created_by)
    .bind(expires_at)
    .bind(email)
    .execute(db)
    .await?;
    Ok(done.last_insert_rowid())
}

/// The link with this token hash, whatever its state.
pub async fn find_by_hash(
    db: impl SqliteExecutor<'_>,
    token_hash: &str,
) -> anyhow::Result<Option<AccountLink>> {
    let sql = format!("SELECT {COLUMNS} FROM account_links WHERE token_hash = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(token_hash)
        .fetch_optional(db)
        .await?)
}

/// The link with this ID, whatever its state.
pub async fn find_by_id(
    db: impl SqliteExecutor<'_>,
    id: i64,
) -> anyhow::Result<Option<AccountLink>> {
    let sql = format!("SELECT {COLUMNS} FROM account_links WHERE id = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(db)
        .await?)
}

/// Revoke at `now` every unused, unrevoked reset link for this account;
/// returns the number of rows revoked.
pub async fn revoke_resets_for(
    db: impl SqliteExecutor<'_>,
    user_id: i64,
    now: &str,
) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "UPDATE account_links SET revoked_at = ? \
         WHERE kind = 'reset' AND user_id = ? AND used_at IS NULL AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(user_id)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

/// Mark the link used at `now`, and record the account it created
/// (`user_id`, for an invite). Returns whether a live row was updated, so a
/// second use of the same link fails.
pub async fn mark_used(
    db: impl SqliteExecutor<'_>,
    id: i64,
    user_id: Option<i64>,
    now: &str,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE account_links SET used_at = ?, user_id = COALESCE(?, user_id) \
         WHERE id = ? AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ?",
    )
    .bind(now)
    .bind(user_id)
    .bind(id)
    .bind(now)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Revoke one link at `now`, if it is still unused and unrevoked.
pub async fn revoke(db: impl SqliteExecutor<'_>, id: i64, now: &str) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE account_links SET revoked_at = ? \
         WHERE id = ? AND used_at IS NULL AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(id)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Revoke at `now` every unused, unrevoked link that this account created
/// (used when the account is locked or demoted); returns the number of rows
/// revoked.
pub async fn revoke_created_by(
    db: impl SqliteExecutor<'_>,
    creator_id: i64,
    now: &str,
) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "UPDATE account_links SET revoked_at = ? \
         WHERE created_by = ? AND used_at IS NULL AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(creator_id)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

/// Invites that are unused, unrevoked and not expired at `now`, newest first.
pub async fn pending_invites(
    db: impl SqliteExecutor<'_>,
    now: &str,
) -> anyhow::Result<Vec<AccountLink>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM account_links WHERE kind = 'invite' \
         AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ? \
         ORDER BY id DESC"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(now)
        .fetch_all(db)
        .await?)
}

/// How many invites are unused, unrevoked and not expired at `now`.
pub async fn count_pending_invites(db: impl SqliteExecutor<'_>, now: &str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM account_links WHERE kind = 'invite' \
         AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ?",
    )
    .bind(now)
    .fetch_one(db)
    .await?)
}

/// The live invite bound to this address (compared case-insensitively), if
/// any. `email` is trimmed by the caller.
pub async fn pending_invite_with_email(
    db: impl SqliteExecutor<'_>,
    email: &str,
    now: &str,
) -> anyhow::Result<Option<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM account_links WHERE kind = 'invite' AND lower(email) = lower(?) \
         AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ? ORDER BY id DESC LIMIT 1",
    )
    .bind(email)
    .bind(now)
    .fetch_optional(db)
    .await?)
}

/// Delete used, revoked or expired links created before `cutoff`.
pub async fn purge_older_than(db: impl SqliteExecutor<'_>, cutoff: &str) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "DELETE FROM account_links WHERE created_at < ? \
         AND (used_at IS NOT NULL OR revoked_at IS NOT NULL OR expires_at < ?)",
    )
    .bind(cutoff)
    .bind(cutoff)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::users;

    const NOW: &str = "2026-06-01T00:00:00.000Z";
    const LATER: &str = "2026-06-03T00:00:00.000Z";
    const PAST: &str = "2026-05-01T00:00:00.000Z";

    async fn invite(db: &sqlx::SqlitePool, hash: &str, by: i64, expires: &str) -> i64 {
        insert(
            db,
            "invite",
            hash,
            None,
            Some("New"),
            Some("author"),
            Some(by),
            expires,
            None,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn invite_lifecycle() {
        let (_dir, db) = test_db().await;
        let admin = users::insert(&db.write, "a", "A", None).await.unwrap();
        let id = invite(&db.write, "h1", admin, LATER).await;
        let link = find_by_hash(&db.read, "h1").await.unwrap().unwrap();
        assert_eq!((link.id, link.kind.as_str()), (id, "invite"));
        assert_eq!(link.role.as_deref(), Some("author"));
        assert_eq!(pending_invites(&db.read, NOW).await.unwrap().len(), 1);
        assert!(
            pending_invites(&db.read, "2026-06-09T00:00:00.000Z")
                .await
                .unwrap()
                .is_empty()
        );

        let new_user = users::insert_with_role(&db.write, "n", "New", "h", "author")
            .await
            .unwrap();
        assert!(mark_used(&db.write, id, Some(new_user), NOW).await.unwrap());
        assert!(!mark_used(&db.write, id, Some(new_user), NOW).await.unwrap());
        let link = find_by_hash(&db.read, "h1").await.unwrap().unwrap();
        assert_eq!(link.user_id, Some(new_user));
        assert!(pending_invites(&db.read, NOW).await.unwrap().is_empty());
        assert!(find_by_hash(&db.read, "nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn expired_link_cannot_be_used_and_revoke_blocks_use() {
        let (_dir, db) = test_db().await;
        let admin = users::insert(&db.write, "a", "A", None).await.unwrap();
        let old = invite(&db.write, "old", admin, PAST).await;
        assert!(!mark_used(&db.write, old, None, NOW).await.unwrap());
        let id = invite(&db.write, "h", admin, LATER).await;
        assert!(revoke(&db.write, id, NOW).await.unwrap());
        assert!(!revoke(&db.write, id, NOW).await.unwrap());
        assert!(!mark_used(&db.write, id, None, NOW).await.unwrap());
    }

    #[tokio::test]
    async fn revoke_created_by_counts_only_live_links() {
        let (_dir, db) = test_db().await;
        let a = users::insert(&db.write, "a", "A", None).await.unwrap();
        let b = users::insert(&db.write, "b", "B", None).await.unwrap();
        invite(&db.write, "1", a, LATER).await;
        let used = invite(&db.write, "2", a, LATER).await;
        invite(&db.write, "3", b, LATER).await;
        mark_used(&db.write, used, None, NOW).await.unwrap();
        assert_eq!(revoke_created_by(&db.write, a, NOW).await.unwrap(), 1);
        assert_eq!(pending_invites(&db.read, NOW).await.unwrap().len(), 1);
        // Stamped with the caller's clock, like every other revoke.
        let revoked = find_by_hash(&db.read, "1").await.unwrap().unwrap();
        assert_eq!(revoked.revoked_at.as_deref(), Some(NOW));
    }

    #[tokio::test]
    async fn purge_removes_dead_old_rows_only() {
        let (_dir, db) = test_db().await;
        let a = users::insert(&db.write, "a", "A", None).await.unwrap();
        invite(&db.write, "live", a, "2099-01-01T00:00:00.000Z").await;
        let revoked = invite(&db.write, "revoked", a, "2099-01-01T00:00:00.000Z").await;
        invite(&db.write, "expired", a, PAST).await;
        revoke(&db.write, revoked, NOW).await.unwrap();
        // Rows made just now are newer than the cutoff.
        assert_eq!(purge_older_than(&db.write, PAST).await.unwrap(), 0);
        sqlx::query("UPDATE account_links SET created_at = ?")
            .bind("2026-01-01T00:00:00.000Z")
            .execute(&db.write)
            .await
            .unwrap();
        // The live invite survives even when it is old; dead ones go.
        assert_eq!(
            purge_older_than(&db.write, "2026-06-01T00:00:00.000Z")
                .await
                .unwrap(),
            2
        );
        assert!(find_by_hash(&db.read, "live").await.unwrap().is_some());
        assert!(find_by_hash(&db.read, "revoked").await.unwrap().is_none());
        assert!(find_by_hash(&db.read, "expired").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn pending_invite_with_email_matches_live_invites_only() {
        let (_dir, db) = test_db().await;
        let admin = users::insert(&db.write, "a", "A", None).await.unwrap();
        let mk = |hash: &'static str, expires: &'static str| {
            let pool = db.write.clone();
            async move {
                insert(
                    &pool,
                    "invite",
                    hash,
                    None,
                    None,
                    Some("author"),
                    Some(admin),
                    expires,
                    Some("lan@gmail.com"),
                )
                .await
                .unwrap()
            }
        };
        let old = mk("old", PAST).await;
        let live = mk("live", LATER).await;
        let found = pending_invite_with_email(&db.read, "LAN@gmail.com", NOW).await;
        assert_eq!(found.unwrap(), Some(live));
        assert_eq!(
            find_by_id(&db.read, old)
                .await
                .unwrap()
                .unwrap()
                .email
                .as_deref(),
            Some("lan@gmail.com")
        );
        assert!(revoke(&db.write, live, NOW).await.unwrap());
        let found = pending_invite_with_email(&db.read, "lan@gmail.com", NOW).await;
        assert_eq!(found.unwrap(), None);
    }
}
