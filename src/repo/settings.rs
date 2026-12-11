//! Site-wide key/value settings (values stored as JSON).

use std::collections::HashMap;

use anyhow::Context;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::SqliteExecutor;

/// Read a setting and decode its JSON value; `None` when the key is missing.
pub async fn get<T: DeserializeOwned>(
    pool: impl SqliteExecutor<'_>,
    key: &str,
) -> anyhow::Result<Option<T>> {
    let raw: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .with_context(|| format!("cannot read setting {key}"))?;
    raw.map(|v| serde_json::from_str(&v))
        .transpose()
        .with_context(|| format!("setting {key} has an unexpected value"))
}

/// Read a setting's stored text, undecoded; `None` when the key is missing.
/// Only a database failure is an error.
pub async fn get_raw(pool: impl SqliteExecutor<'_>, key: &str) -> anyhow::Result<Option<String>> {
    sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .with_context(|| format!("cannot read setting {key}"))
}

/// Read several settings at once (one statement) and decode their JSON
/// values; missing keys are absent from the map.
pub async fn get_many<T: DeserializeOwned>(
    pool: impl SqliteExecutor<'_>,
    keys: &[&str],
) -> anyhow::Result<HashMap<String, T>> {
    let wanted = serde_json::to_string(keys).context("cannot encode setting keys")?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT key, value FROM settings WHERE key IN (SELECT value FROM json_each(?))",
    )
    .bind(wanted)
    .fetch_all(pool)
    .await
    .context("cannot read settings")?;
    rows.into_iter()
        .map(|(key, raw)| {
            let value = serde_json::from_str(&raw)
                .with_context(|| format!("setting {key} has an unexpected value"))?;
            Ok((key, value))
        })
        .collect()
}

/// Insert or replace a setting, stored as JSON.
pub async fn set<T: Serialize + ?Sized>(
    pool: impl SqliteExecutor<'_>,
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

/// Delete a setting; missing keys are fine.
pub async fn delete(pool: impl SqliteExecutor<'_>, key: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM settings WHERE key = ?")
        .bind(key)
        .execute(pool)
        .await
        .with_context(|| format!("cannot delete setting {key}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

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
    async fn get_many_reads_present_keys_only() {
        let (_dir, db) = test_db().await;
        set(&db.write, "a", "one").await.unwrap();
        let found: HashMap<String, String> = get_many(&db.read, &["a", "site_title", "nope"])
            .await
            .unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found["a"], "one");
        assert_eq!(found["site_title"], "Featherpost");
    }

    #[tokio::test]
    async fn delete_removes_the_key() {
        let (_dir, db) = test_db().await;
        set(&db.write, "a", "one").await.unwrap();
        delete(&db.write, "a").await.unwrap();
        delete(&db.write, "a").await.unwrap();
        assert!(get::<String>(&db.read, "a").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn get_raw_returns_the_stored_text() {
        let (_dir, db) = test_db().await;
        set(&db.write, "a", "one").await.unwrap();
        assert_eq!(
            get_raw(&db.read, "a").await.unwrap().as_deref(),
            Some("\"one\"")
        );
        assert_eq!(get_raw(&db.read, "nope").await.unwrap(), None);
        db.read.close().await;
        assert!(get_raw(&db.read, "a").await.is_err());
    }

    #[tokio::test]
    async fn wrong_type_is_an_error() {
        let (_dir, db) = test_db().await;
        set(&db.write, "n", &42).await.unwrap();
        assert!(get::<String>(&db.read, "n").await.is_err());
    }
}
