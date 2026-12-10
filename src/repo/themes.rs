//! The `themes` table: installed (uploaded) theme versions.

use anyhow::Context;
use sqlx::SqliteExecutor;

/// One installed version.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Row {
    pub name: String,
    pub version: String,
    pub size_bytes: i64,
    pub file_count: i64,
    pub sha256: String,
    pub installed_at: String,
}

/// What [`insert`] writes.
pub struct NewTheme<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub size_bytes: i64,
    pub file_count: i64,
    pub sha256: &'a str,
    pub installed_by: Option<i64>,
}

/// Every installed version, in no particular order.
pub async fn all(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<Row>> {
    sqlx::query_as("SELECT name, version, size_bytes, file_count, sha256, installed_at FROM themes")
        .fetch_all(db)
        .await
        .context("cannot read themes")
}

/// The version `name` `version`, if installed.
pub async fn find(
    db: impl SqliteExecutor<'_>,
    name: &str,
    version: &str,
) -> anyhow::Result<Option<Row>> {
    sqlx::query_as(
        "SELECT name, version, size_bytes, file_count, sha256, installed_at FROM themes \
         WHERE name = ? AND version = ?",
    )
    .bind(name)
    .bind(version)
    .fetch_optional(db)
    .await
    .with_context(|| format!("cannot read theme {name} {version}"))
}

/// Insert a version; `Ok(false)` when that name and version already exist.
pub async fn insert(db: impl SqliteExecutor<'_>, theme: &NewTheme<'_>) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "INSERT INTO themes (name, version, size_bytes, file_count, sha256, installed_by) \
         VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (name, version) DO NOTHING",
    )
    .bind(theme.name)
    .bind(theme.version)
    .bind(theme.size_bytes)
    .bind(theme.file_count)
    .bind(theme.sha256)
    .bind(theme.installed_by)
    .execute(db)
    .await
    .with_context(|| format!("cannot record theme {} {}", theme.name, theme.version))?;
    Ok(done.rows_affected() == 1)
}

/// Delete a version; `false` when it was not installed.
pub async fn delete(
    db: impl SqliteExecutor<'_>,
    name: &str,
    version: &str,
) -> anyhow::Result<bool> {
    let done = sqlx::query("DELETE FROM themes WHERE name = ? AND version = ?")
        .bind(name)
        .bind(version)
        .execute(db)
        .await
        .with_context(|| format!("cannot delete theme {name} {version}"))?;
    Ok(done.rows_affected() == 1)
}

/// How many versions of `name` are installed.
pub async fn count_versions(db: impl SqliteExecutor<'_>, name: &str) -> anyhow::Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM themes WHERE name = ?")
        .bind(name)
        .fetch_one(db)
        .await
        .with_context(|| format!("cannot count versions of theme {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

    fn new<'a>(name: &'a str, version: &'a str) -> NewTheme<'a> {
        NewTheme {
            name,
            version,
            size_bytes: 10,
            file_count: 2,
            sha256: "ab",
            installed_by: None,
        }
    }

    #[tokio::test]
    async fn insert_find_count_delete() {
        let (_dir, db) = test_db().await;
        assert!(insert(&db.write, &new("paper", "1.0.0")).await.unwrap());
        assert!(!insert(&db.write, &new("paper", "1.0.0")).await.unwrap());
        assert!(insert(&db.write, &new("paper", "1.1.0")).await.unwrap());
        let row = find(&db.read, "paper", "1.0.0").await.unwrap().unwrap();
        assert_eq!((row.size_bytes, row.file_count), (10, 2));
        assert!(row.installed_at.ends_with('Z'));
        assert_eq!(count_versions(&db.read, "paper").await.unwrap(), 2);
        assert_eq!(all(&db.read).await.unwrap().len(), 2);
        assert!(delete(&db.write, "paper", "1.0.0").await.unwrap());
        assert!(!delete(&db.write, "paper", "1.0.0").await.unwrap());
        assert!(find(&db.read, "paper", "1.0.0").await.unwrap().is_none());
        assert_eq!(count_versions(&db.read, "paper").await.unwrap(), 1);
    }
}
