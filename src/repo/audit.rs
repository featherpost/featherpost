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

/// A group of actions the audit page filters by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    All,
    /// Refused attempts: actions ending in `_failed`.
    Failed,
    Login,
    Posts,
    Media,
    /// Themes, logo, icon, cover, fonts and the blog's details.
    Blog,
    About,
    Portfolio,
    /// Accounts, invites and the `fpost` account commands.
    Users,
    /// Alerts, backups, storage, system and setup.
    Settings,
}

/// The `settings.*` actions that belong to the blog's look and details.
const BLOG_SETTINGS: &str =
    "'settings.logo', 'settings.icon', 'settings.cover', 'settings.fonts', 'settings.site_changed'";

impl Group {
    /// The SQL condition on `a.action` (fixed text, no input).
    fn clause(self) -> String {
        match self {
            Group::All => "1".into(),
            Group::Failed => r"a.action LIKE '%\_failed' ESCAPE '\'".into(),
            Group::Login => "a.action LIKE 'auth.%'".into(),
            Group::Posts => "a.action LIKE 'post.%'".into(),
            Group::Media => "a.action LIKE 'media.%'".into(),
            Group::Blog => format!("(a.action LIKE 'theme.%' OR a.action IN ({BLOG_SETTINGS}))"),
            Group::About => "a.action LIKE 'about.%'".into(),
            Group::Portfolio => "a.action LIKE 'portfolio.%'".into(),
            Group::Users => {
                "(a.action LIKE 'user.%' OR a.action LIKE 'account.%' OR a.action LIKE 'cli.%')"
                    .into()
            }
            Group::Settings => format!(
                "((a.action LIKE 'settings.%' AND a.action NOT IN ({BLOG_SETTINGS})) \
                 OR a.action LIKE 'backup.%' OR a.action LIKE 'storage.%' \
                 OR a.action LIKE 'alerts.%' OR a.action LIKE 'setup.%' \
                 OR a.action LIKE 'site.%')"
            ),
        }
    }
}

/// Whose actions the audit page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Anyone,
    User(i64),
    /// The `fpost` commands (no account).
    Cli,
}

impl Who {
    /// The SQL condition on `a.user_id` and `a.action` (fixed text; a
    /// user id is bound).
    fn clause(self) -> &'static str {
        match self {
            Who::Anyone => "1",
            Who::User(_) => "a.user_id = ?",
            Who::Cli => "(a.user_id IS NULL AND a.action LIKE 'cli.%')",
        }
    }
}

/// Actions whose target is an account id (the others name an invite or
/// reset link by its id, or something else).
const ACCOUNT_TARGETS: &str = "'user.disabled', 'user.enabled', 'user.google_unlinked', \
    'user.role_changed', 'user.sessions_revoked', 'user.reset_link_created', 'user.joined', \
    'cli.admin_created', 'cli.password_reset'";

/// One audit row with the names it points to, as they are now.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AuditRow {
    pub id: i64,
    pub user_id: Option<i64>,
    /// The actor's display name.
    pub user_name: Option<String>,
    pub action: String,
    pub target: Option<String>,
    pub detail: String,
    pub created_at: String,
    /// For a `post:<id>` target that still exists.
    pub post_title: Option<String>,
    pub post_trashed: Option<bool>,
    /// For a `media:<id>` target that still exists.
    pub media_name: Option<String>,
    /// For an account target.
    pub account_name: Option<String>,
}

/// One page of rows, newest first: `limit` rows after `offset`.
pub async fn page(
    db: impl SqliteExecutor<'_>,
    group: Group,
    who: Who,
    limit: i64,
    offset: i64,
) -> anyhow::Result<Vec<AuditRow>> {
    let sql = format!(
        "SELECT a.id, a.user_id, u.display_name AS user_name, a.action, a.target, a.detail, \
                a.created_at, p.title AS post_title, (p.deleted_at IS NOT NULL) AS post_trashed, \
                m.original_name AS media_name, tu.display_name AS account_name \
         FROM audit_log a \
         LEFT JOIN users u ON u.id = a.user_id \
         LEFT JOIN posts p ON a.target LIKE 'post:%' \
              AND p.id = CAST(substr(a.target, 6) AS INTEGER) \
         LEFT JOIN media m ON a.target LIKE 'media:%' \
              AND m.id = CAST(substr(a.target, 7) AS INTEGER) \
         LEFT JOIN users tu ON a.action IN ({ACCOUNT_TARGETS}) \
              AND tu.id = CAST(a.target AS INTEGER) \
         WHERE {} AND {} \
         ORDER BY a.id DESC LIMIT ? OFFSET ?",
        group.clause(),
        who.clause()
    );
    // Every part of `sql` is fixed text chosen above; values are bound.
    let mut query = sqlx::query_as::<_, AuditRow>(sqlx::AssertSqlSafe(sql));
    if let Who::User(id) = who {
        query = query.bind(id);
    }
    Ok(query.bind(limit).bind(offset).fetch_all(db).await?)
}

/// How many rows match `group` and `who`.
pub async fn count(db: impl SqliteExecutor<'_>, group: Group, who: Who) -> anyhow::Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM audit_log a WHERE {} AND {}",
        group.clause(),
        who.clause()
    );
    // Fixed text only, as in `page`.
    let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql));
    if let Who::User(id) = who {
        query = query.bind(id);
    }
    Ok(query.fetch_one(db).await?)
}

/// The accounts that appear in the log as actors, by display name.
pub async fn actors(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<(i64, String)>> {
    Ok(sqlx::query_as(
        "SELECT u.id, u.display_name FROM users u \
         WHERE EXISTS (SELECT 1 FROM audit_log a WHERE a.user_id = u.id) \
         ORDER BY u.display_name COLLATE NOCASE, u.id",
    )
    .fetch_all(db)
    .await?)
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

    #[tokio::test]
    async fn the_site_reset_is_a_settings_action() {
        let (_dir, db) = test_db().await;
        let empty = serde_json::json!({});
        insert(
            &db.write,
            None,
            "site.reset",
            Some("settings:system"),
            &empty,
        )
        .await
        .unwrap();
        let rows = page(&db.read, Group::Settings, Who::Anyone, 50, 0)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "site.reset");
    }

    #[tokio::test]
    async fn pages_filter_by_group_and_actor() {
        let (_dir, db) = test_db().await;
        let admin: i64 = sqlx::query_scalar(
            "INSERT INTO users (username, display_name, password_hash) VALUES ('a', 'Ann', 'x') RETURNING id",
        )
        .fetch_one(&db.write)
        .await
        .unwrap();
        let empty = serde_json::json!({});
        for (user, action, target) in [
            (Some(admin), "auth.login_succeeded", None),
            (Some(admin), "auth.login_failed", None),
            (None, "auth.login_failed", None),
            (Some(admin), "settings.logo", Some("site_image:logo")),
            (Some(admin), "settings.alerts", Some("settings:alerts")),
            (None, "cli.password_reset", Some("1")),
            (Some(admin), "user.disabled", Some("1")),
            (Some(admin), "user.invited", Some("1")),
        ] {
            insert(&db.write, user, action, target, &empty)
                .await
                .unwrap();
        }
        let actions = |rows: Vec<AuditRow>| rows.into_iter().map(|r| r.action).collect::<Vec<_>>();
        let all = page(&db.read, Group::All, Who::Anyone, 50, 0)
            .await
            .unwrap();
        assert_eq!(all.len(), 8);
        assert_eq!(all[0].action, "user.invited", "newest first");
        // Only account targets are joined to an account.
        assert_eq!(all[0].account_name, None);
        assert_eq!(all[1].account_name.as_deref(), Some("Ann"));
        assert_eq!(
            actions(
                page(&db.read, Group::Failed, Who::Anyone, 50, 0)
                    .await
                    .unwrap()
            ),
            ["auth.login_failed", "auth.login_failed"]
        );
        assert_eq!(
            actions(
                page(&db.read, Group::Blog, Who::Anyone, 50, 0)
                    .await
                    .unwrap()
            ),
            ["settings.logo"]
        );
        assert_eq!(
            actions(
                page(&db.read, Group::Settings, Who::Anyone, 50, 0)
                    .await
                    .unwrap()
            ),
            ["settings.alerts"]
        );
        assert_eq!(
            actions(page(&db.read, Group::Users, Who::Cli, 50, 0).await.unwrap()),
            ["cli.password_reset"]
        );
        assert_eq!(
            page(&db.read, Group::Login, Who::User(admin), 50, 0)
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            page(&db.read, Group::All, Who::Anyone, 3, 6)
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(count(&db.read, Group::All, Who::Anyone).await.unwrap(), 8);
        assert_eq!(
            count(&db.read, Group::Login, Who::User(admin))
                .await
                .unwrap(),
            2
        );
        assert_eq!(count(&db.read, Group::Users, Who::Cli).await.unwrap(), 1);
        assert_eq!(
            actors(&db.read).await.unwrap(),
            [(admin, "Ann".to_string())]
        );
    }
}
