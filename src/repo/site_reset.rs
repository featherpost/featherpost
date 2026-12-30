//! The site reset: which settings go back to their defaults, and the
//! statements that clear them together with the traces of testing (themes,
//! site images, page views, notifications, the audit log). Posts, media,
//! users, backups and everything else are never touched.
//!
//! The settings list is an allowlist: a key added to the app later is kept
//! until someone decides it belongs here. The classification test fails for
//! a key that is in neither list.

use anyhow::Context;
use serde::Serialize;
use sqlx::{SqliteConnection, SqliteExecutor};

/// Settings reset by name.
pub const RESET_KEYS: &[&str] = &[
    "site_description",
    "site_cover_position",
    "active_theme",
    "update_check",
    // "Already notified" flags: a warning that is still true comes back on
    // the next check.
    "backup_unset_notified",
    "backup_stale_notified",
    "update_notified",
    "alert_disk_level",
    "alert_disk_sent_at",
];

/// Settings reset by prefix: fonts, the saved options of every theme, the
/// alert channels.
pub const RESET_PREFIXES: &[&str] = &["font_", "theme_options.", "alert_email_", "alert_telegram_"];

/// Settings kept by name (the site's title, language and time zone, and
/// the storage measurement).
pub const KEEP_KEYS: &[&str] = &[
    "site_title",
    "site_language",
    "site_timezone",
    "storage_snapshot",
    "alert_disk_external",
    "update_latest",
    // A reset must not let an older store index back in.
    "theme_store_sequence",
];

/// Settings kept by prefix: backup state and configuration, the disk alert
/// state, update state, error and storage counters. A key that is in
/// [`RESET_KEYS`] or [`RESET_PREFIXES`] is reset even when one of these
/// matches.
pub const KEEP_PREFIXES: &[&str] = &["backup_", "alert_disk_", "update_", "error.", "storage."];

/// Whether the reset deletes setting `key`.
pub fn is_reset_key(key: &str) -> bool {
    RESET_KEYS.contains(&key) || RESET_PREFIXES.iter().any(|p| key.starts_with(p))
}

/// Whether `key` is explicitly kept (and not reset).
pub fn is_keep_key(key: &str) -> bool {
    !is_reset_key(key)
        && (KEEP_KEYS.contains(&key) || KEEP_PREFIXES.iter().any(|p| key.starts_with(p)))
}

/// What a reset clears (or, from [`counts`], would clear).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Cleared {
    pub settings: u64,
    /// Uploaded themes as `(name, version)`.
    pub themes: Vec<(String, String)>,
    pub site_images: u64,
    /// Rows of the three page-view tables.
    pub view_days: u64,
    pub notifications: u64,
    pub audit_rows: u64,
}

/// A LIKE pattern matching keys that start with `prefix` (`_`, `%` and the
/// escape character itself taken literally; used with `ESCAPE '\'`).
fn like_prefix(prefix: &str) -> String {
    let mut pattern = String::with_capacity(prefix.len() + 2);
    for c in prefix.chars() {
        if matches!(c, '_' | '%' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// The two JSON arrays the settings statements bind: exact keys, LIKE
/// patterns.
fn reset_binds() -> anyhow::Result<(String, String)> {
    let patterns: Vec<String> = RESET_PREFIXES.iter().map(|p| like_prefix(p)).collect();
    Ok((
        serde_json::to_string(RESET_KEYS).context("cannot encode the reset keys")?,
        serde_json::to_string(&patterns).context("cannot encode the reset prefixes")?,
    ))
}

const RESET_WHERE: &str = "key IN (SELECT value FROM json_each(?)) \
     OR EXISTS (SELECT 1 FROM json_each(?) p WHERE settings.key LIKE p.value ESCAPE '\\')";

const VIEW_TABLES: [&str; 3] = ["site_views", "post_views", "referrer_views"];

/// Clear the settings on the allowlist and the test traces, in the given
/// transaction. The caller writes the audit row after this and commits.
pub async fn wipe(tx: &mut SqliteConnection) -> anyhow::Result<Cleared> {
    let (keys, patterns) = reset_binds()?;
    let settings = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM settings WHERE {RESET_WHERE}"
    )))
    .bind(keys)
    .bind(patterns)
    .execute(&mut *tx)
    .await
    .context("cannot reset settings")?
    .rows_affected();

    let themes: Vec<(String, String)> =
        sqlx::query_as("SELECT name, version FROM themes ORDER BY name, version")
            .fetch_all(&mut *tx)
            .await
            .context("cannot list themes")?;
    sqlx::query("DELETE FROM themes")
        .execute(&mut *tx)
        .await
        .context("cannot delete themes")?;

    let site_images = delete_all(&mut *tx, "site_images").await?;
    let mut view_days = 0;
    for table in VIEW_TABLES {
        view_days += delete_all(&mut *tx, table).await?;
    }
    // Deliveries go with their notification (ON DELETE CASCADE).
    let notifications = delete_all(&mut *tx, "notifications").await?;
    // Earlier resets stay on record: a second reset must not erase what
    // the first one cleared.
    let audit_rows = sqlx::query("DELETE FROM audit_log WHERE action != 'site.reset'")
        .execute(&mut *tx)
        .await
        .context("cannot delete audit_log")?
        .rows_affected();

    Ok(Cleared {
        settings,
        themes,
        site_images,
        view_days,
        notifications,
        audit_rows,
    })
}

async fn delete_all(tx: &mut SqliteConnection, table: &str) -> anyhow::Result<u64> {
    Ok(
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
            .execute(tx)
            .await
            .with_context(|| format!("cannot empty {table}"))?
            .rows_affected(),
    )
}

/// The numbers [`wipe`] would return, without deleting anything.
pub async fn counts(db: impl SqliteExecutor<'_> + Copy) -> anyhow::Result<Cleared> {
    let (keys, patterns) = reset_binds()?;
    let settings: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM settings WHERE {RESET_WHERE}"
    )))
    .bind(keys)
    .bind(patterns)
    .fetch_one(db)
    .await
    .context("cannot count settings")?;
    let themes: Vec<(String, String)> =
        sqlx::query_as("SELECT name, version FROM themes ORDER BY name, version")
            .fetch_all(db)
            .await
            .context("cannot list themes")?;
    let site_images = count(db, "site_images").await?;
    let mut view_days = 0;
    for table in VIEW_TABLES {
        view_days += count(db, table).await?;
    }
    Ok(Cleared {
        settings: settings.unsigned_abs(),
        themes,
        site_images,
        view_days,
        notifications: count(db, "notifications").await?,
        audit_rows: {
            let n: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action != 'site.reset'")
                    .fetch_one(db)
                    .await
                    .context("cannot count audit_log")?;
            n.unsigned_abs()
        },
    })
}

/// What a reset keeps, counted for the confirm page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    /// Every post, trashed ones included, but not the About page or the
    /// portfolio: the page shows them on lines of their own.
    pub posts: u64,
    pub media: u64,
    /// Every account, locked ones included.
    pub members: u64,
}

/// The numbers of what a reset keeps.
pub async fn kept(db: impl SqliteExecutor<'_> + Copy) -> anyhow::Result<Kept> {
    Ok(Kept {
        posts: {
            let n: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM posts WHERE placement NOT IN ('about', 'portfolio')",
            )
            .fetch_one(db)
            .await
            .context("cannot count posts")?;
            n.unsigned_abs()
        },
        media: count(db, "media").await?,
        members: count(db, "users").await?,
    })
}

/// The first day with page views (`YYYY-MM-DD`), if any.
pub async fn first_view_day(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<String>> {
    sqlx::query_scalar("SELECT MIN(day) FROM site_views")
        .fetch_one(db)
        .await
        .context("cannot read the first view day")
}

async fn count(db: impl SqliteExecutor<'_>, table: &str) -> anyhow::Result<u64> {
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(db)
        .await
        .with_context(|| format!("cannot count {table}"))?;
    Ok(n.unsigned_abs())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::db::test_db;
    use crate::repo::settings;

    async fn keys(db: &crate::db::Db) -> Vec<String> {
        sqlx::query_scalar("SELECT key FROM settings ORDER BY key")
            .fetch_all(&db.read)
            .await
            .unwrap()
    }

    async fn rows(db: &crate::db::Db, table: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(&db.read)
            .await
            .unwrap()
    }

    async fn run(db: &crate::db::Db, sql: &'static str) {
        sqlx::query(sql).execute(&db.write).await.unwrap();
    }

    #[tokio::test]
    async fn wipe_clears_allowlisted_settings_only() {
        let (_dir, db) = test_db().await;
        let gone = [
            "site_description",
            "font_body",
            "theme_options.x",
            "alert_email_to",
            "update_check",
            "backup_stale_notified",
        ];
        let kept = [
            "site_title",
            "site_language",
            "site_timezone",
            "backup_chain",
            "backup_last_seq",
            "alert_disk_external",
            "storage_snapshot",
        ];
        for key in gone.iter().chain(&kept) {
            settings::set(&db.write, key, &1).await.unwrap();
        }
        let mut tx = db.write.begin().await.unwrap();
        let cleared = wipe(&mut tx).await.unwrap();
        tx.commit().await.unwrap();

        assert_eq!(cleared.settings, gone.len() as u64);
        let mut want: Vec<String> = kept.iter().map(|k| k.to_string()).collect();
        want.sort();
        assert_eq!(keys(&db).await, want);
    }

    async fn seed_traces(db: &crate::db::Db) {
        for sql in [
            "INSERT INTO users (id, username, display_name, role) VALUES (1, 'a', 'A', 'admin')",
            "INSERT INTO posts (id, author_id, title) VALUES (1, 1, 'One')",
            "INSERT INTO media (sha256, path, mime, size_bytes, width, height, original_name) \
             VALUES ('aa', 'aa/aa.png', 'image/png', 1, 1, 1, 'a.png')",
            "INSERT INTO themes (name, version, size_bytes, file_count, sha256) \
             VALUES ('paper', '1.2.0', 1, 1, 'ab')",
            "INSERT INTO site_images (kind, content_type, bytes, width, height, hash, original_name) \
             VALUES ('logo', 'image/png', x'00', 1, 1, 'ab', 'l.png')",
            "INSERT INTO site_views (day, views) VALUES ('2026-12-01', 3)",
            "INSERT INTO post_views (post_id, day, views) VALUES (1, '2026-12-01', 2)",
            "INSERT INTO referrer_views (day, host, views) VALUES ('2026-12-01', 'x.org', 1)",
            "INSERT INTO audit_log (action) VALUES ('a'), ('b')",
        ] {
            run(db, sql).await;
        }
        settings::set(&db.write, "site_description", &"x")
            .await
            .unwrap();
        let id = crate::repo::notifications::insert(
            &db.write,
            "disk.level",
            "info",
            &serde_json::json!({}),
            None,
        )
        .await
        .unwrap();
        crate::repo::notifications::insert_delivery(&db.write, id, "email")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn wipe_clears_tables_and_keeps_content() {
        let (_dir, db) = test_db().await;
        seed_traces(&db).await;
        let mut tx = db.write.begin().await.unwrap();
        let cleared = wipe(&mut tx).await.unwrap();
        tx.commit().await.unwrap();

        for table in [
            "themes",
            "site_images",
            "site_views",
            "post_views",
            "referrer_views",
            "notifications",
            "notification_deliveries",
            "audit_log",
        ] {
            assert_eq!(rows(&db, table).await, 0, "{table}");
        }
        assert_eq!(rows(&db, "posts").await, 1);
        assert_eq!(rows(&db, "media").await, 1);
        assert_eq!(rows(&db, "users").await, 1);
        assert_eq!(cleared.themes, [("paper".to_string(), "1.2.0".to_string())]);
        assert_eq!(cleared.site_images, 1);
        assert_eq!(cleared.view_days, 3);
        assert_eq!(cleared.notifications, 1);
        assert_eq!(cleared.audit_rows, 2);
    }

    #[tokio::test]
    async fn counts_matches_wipe() {
        let (_dir, db) = test_db().await;
        seed_traces(&db).await;
        let before = counts(&db.read).await.unwrap();
        assert_eq!(rows(&db, "themes").await, 1, "counts deletes nothing");
        let mut tx = db.write.begin().await.unwrap();
        let cleared = wipe(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(before, cleared);
    }

    #[test]
    fn reset_wins_over_keep() {
        assert!(is_reset_key("backup_stale_notified"));
        assert!(!is_keep_key("backup_stale_notified"));
        assert!(is_reset_key("alert_disk_level"));
        assert!(is_keep_key("alert_disk_external"));
        assert!(!is_reset_key("backup_chain"));
        assert!(!is_reset_key("fontx"));
    }

    #[tokio::test]
    async fn like_prefix_takes_underscore_literally() {
        let (_dir, db) = test_db().await;
        // `font_` must not match `fontX`.
        settings::set(&db.write, "fontXbody", &1).await.unwrap();
        settings::set(&db.write, "font_body", &1).await.unwrap();
        let mut tx = db.write.begin().await.unwrap();
        wipe(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
        assert!(keys(&db).await.contains(&"fontXbody".to_string()));
        assert!(!keys(&db).await.contains(&"font_body".to_string()));
    }

    /// Keys in test code, and names that are not settings (throttle keys).
    const TEST_ONLY: &[&str] = &[
        "a",
        "x",
        "y",
        "nope",
        "huge",
        "drive",
        "ftp",
        "alerts:test",
        "backup:run",
    ];

    fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// The first string literal in `text`, if any.
    fn literal(text: &str) -> Option<&str> {
        let rest = &text[text.find('"')? + 1..];
        Some(&rest[..rest.find('"')?])
    }

    /// Every settings key the source names: `const X_KEY: &str = "…"` (or
    /// `_SETTING`), and a literal second argument of `settings::set` /
    /// `settings::delete`.
    fn written_keys(source: &str) -> Vec<String> {
        let mut found = Vec::new();
        for line in source.lines() {
            let line = line.trim();
            if let Some(rest) = line
                .strip_prefix("const ")
                .or_else(|| line.strip_prefix("pub const "))
                .or_else(|| line.strip_prefix("pub(crate) const "))
                && let Some((name, value)) = rest.split_once(": &str =")
                && (name.ends_with("_KEY") || name.ends_with("_SETTING"))
                && let Some(key) = literal(value)
            {
                found.push(key.to_string());
            }
        }
        // Built, not written out: tests/settings_keys.rs scans for the calls.
        let calls = [
            ["settings::", "set("].concat(),
            ["settings::", "delete("].concat(),
        ];
        for call in &calls {
            for (at, _) in source.match_indices(call) {
                let args = &source[at + call.len()..];
                let Some((_, second)) = args.split_once(',') else {
                    continue;
                };
                let second = second.trim_start();
                if second.starts_with('"')
                    && let Some(key) = literal(second)
                {
                    found.push(key.to_string());
                }
            }
        }
        found
    }

    #[test]
    fn every_written_key_is_classified() {
        let mut files = Vec::new();
        rust_files(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut unclassified = Vec::new();
        let mut seen = 0;
        for file in files {
            if file.ends_with("repo/site_reset.rs") {
                continue; // this file only names keys in its own tests
            }
            let source = std::fs::read_to_string(&file).unwrap();
            for key in written_keys(&source) {
                seen += 1;
                if !TEST_ONLY.contains(&key.as_str()) && !is_reset_key(&key) && !is_keep_key(&key) {
                    unclassified.push(format!("{key} ({})", file.display()));
                }
            }
        }
        assert!(seen > 30, "the scan found only {seen} keys");
        assert!(
            unclassified.is_empty(),
            "add these settings to RESET_* or KEEP_* in repo/site_reset.rs: {unclassified:?}"
        );
    }
}
