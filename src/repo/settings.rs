//! Site-wide key/value settings (values stored as JSON).

use anyhow::Context;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::SqlitePool;

/// Read a setting and decode its JSON value; `None` when the key is missing.
pub async fn get<T: DeserializeOwned>(pool: &SqlitePool, key: &str) -> anyhow::Result<Option<T>> {
    let raw: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .with_context(|| format!("cannot read setting {key}"))?;
    raw.map(|v| serde_json::from_str(&v))
        .transpose()
        .with_context(|| format!("setting {key} has an unexpected value"))
}

/// Insert or replace a setting, stored as JSON.
pub async fn set<T: Serialize + ?Sized>(
    pool: &SqlitePool,
    key: &str,
    value: &T,
) -> anyhow::Result<()> {
    let json =
        serde_json::to_string(value).with_context(|| format!("cannot encode setting {key}"))?;
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
    )
    .bind(key)
    .bind(json)
    .execute(pool)
    .await
    .with_context(|| format!("cannot write setting {key}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{self, Db};

    async fn test_db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open(&dir.path().join("t.db"), &dir.path().join("backups"))
            .await
            .unwrap();
        (dir, db)
    }

    #[tokio::test]
    async fn reads_seeded_site_title() {
        let (_dir, db) = test_db().await;
        let title: Option<String> = get(&db.read, "site_title").await.unwrap();
        assert_eq!(title.as_deref(), Some("Featherpost"));
    }

    #[tokio::test]
    async fn missing_key_is_none() {
        let (_dir, db) = test_db().await;
        assert!(get::<String>(&db.read, "nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn set_inserts_then_overwrites() {
        let (_dir, db) = test_db().await;
        set(&db.write, "site_title", "Nhật ký").await.unwrap();
        set(&db.write, "site_title", "Nhật ký 2").await.unwrap();
        let title: Option<String> = get(&db.read, "site_title").await.unwrap();
        assert_eq!(title.as_deref(), Some("Nhật ký 2"));
    }

    #[tokio::test]
    async fn wrong_type_is_an_error() {
        let (_dir, db) = test_db().await;
        set(&db.write, "n", &42).await.unwrap();
        assert!(get::<String>(&db.read, "n").await.is_err());
    }
}
