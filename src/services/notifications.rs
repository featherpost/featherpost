//! The admin notification centre: events stored in the database, shown at
//! `/admin/notifications`, and queued for email / Telegram when external.
//!
//! The text is not stored: it is rendered at view time from `kind` and
//! `params` ([`text_key`]) in the reader's language.

use serde_json::Value;
use sqlx::SqliteConnection;

use crate::db::{self, Db};
use crate::repo;
use crate::repo::notifications::Filter;
use crate::services::posts::Page;

/// Notifications per page.
pub const PER_PAGE: u32 = 30;
/// How long notifications are kept.
pub const KEEP: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 90);

/// How serious a notification is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    /// The stored value.
    pub fn code(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }

    /// The severity of a stored value (unknown values read as info).
    pub fn from_code(code: &str) -> Self {
        match code {
            "warning" => Severity::Warning,
            "critical" => Severity::Critical,
            _ => Severity::Info,
        }
    }
}

/// The outside channels an external notification goes to: enabled in the
/// settings and configured in the environment.
#[derive(Clone, Copy, Debug, Default)]
pub struct Channels {
    pub email: bool,
    pub telegram: bool,
}

/// Record a notification inside the caller's transaction, so an event that
/// is rolled back leaves none. When `external`, one delivery is queued per
/// channel in `channels`; the caller wakes the sender after its commit.
pub async fn raise(
    tx: &mut SqliteConnection,
    kind: &str,
    severity: Severity,
    params: &Value,
    external: bool,
    channels: &Channels,
) -> anyhow::Result<i64> {
    let id = repo::notifications::insert(&mut *tx, kind, severity.code(), params).await?;
    if external {
        for (on, channel) in [(channels.email, "email"), (channels.telegram, "telegram")] {
            if on {
                repo::notifications::insert_delivery(&mut *tx, id, channel).await?;
            }
        }
    }
    Ok(id)
}

/// The tabs of the notification page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    All,
    Unread,
    /// Severity warning or critical.
    Warnings,
}

impl Tab {
    fn filter(self) -> Filter {
        match self {
            Tab::All => Filter::All,
            Tab::Unread => Filter::Unread,
            Tab::Warnings => Filter::Warnings,
        }
    }
}

/// One notification, ready for the page.
#[derive(Clone, Debug)]
pub struct NotificationView {
    pub id: i64,
    pub kind: String,
    pub severity: Severity,
    pub params: Value,
    pub read: bool,
    pub created_at: String,
    /// The admin page the notification is about.
    pub link: Option<String>,
}

impl From<repo::notifications::Row> for NotificationView {
    fn from(row: repo::notifications::Row) -> Self {
        let params = serde_json::from_str(&row.params).unwrap_or(Value::Null);
        let link = link(&row.kind, &params);
        Self {
            id: row.id,
            severity: Severity::from_code(&row.severity),
            read: row.read_at.is_some(),
            created_at: row.created_at,
            kind: row.kind,
            params,
            link,
        }
    }
}

/// The admin page a notification links to.
pub fn link(kind: &str, params: &Value) -> Option<String> {
    match kind {
        "disk.level" | "cleanup.finished" => Some("/admin/storage".to_string()),
        "post.scheduled_published" => params
            .get("id")
            .and_then(Value::as_i64)
            .map(|id| format!("/admin/posts/{id}/edit")),
        "theme.installed" => Some("/admin/blog/theme".to_string()),
        "update.available" => Some("/admin/settings/system".to_string()),
        _ => None,
    }
}

/// The admin catalog key of a notification's text. Its `{name}`
/// placeholders are filled from `params`.
pub fn text_key(kind: &str, params: &Value) -> &'static str {
    let param = |name: &str| params.get(name).and_then(Value::as_str);
    match kind {
        "disk.level" if param("level") == Some("ok") => "notif.disk.ok",
        "disk.level" => "notif.disk.warning",
        "post.scheduled_published" => "notif.post_published",
        "theme.installed" => "notif.theme_installed",
        "cleanup.finished" if param("status") == Some("failed") => "notif.cleanup_failed",
        "cleanup.finished" => "notif.cleanup_done",
        "update.available" => "notif.update",
        _ => "notif.unknown",
    }
}

/// Every key [`text_key`] can return.
pub const TEXT_KEYS: [&str; 8] = [
    "notif.disk.warning",
    "notif.disk.ok",
    "notif.post_published",
    "notif.theme_installed",
    "notif.cleanup_done",
    "notif.cleanup_failed",
    "notif.update",
    "notif.unknown",
];

/// One page of a tab, newest first. `page` starts at 1.
pub async fn list(db: &Db, tab: Tab, page: u32) -> anyhow::Result<Page<NotificationView>> {
    let page = page.max(1);
    let filter = tab.filter();
    let total = repo::notifications::count(&db.read, filter).await?;
    let offset = i64::from(page - 1) * i64::from(PER_PAGE);
    let rows = repo::notifications::list(&db.read, filter, i64::from(PER_PAGE), offset).await?;
    Ok(Page {
        items: rows.into_iter().map(NotificationView::from).collect(),
        total,
        page,
        per_page: PER_PAGE,
    })
}

/// How many notifications are unread.
pub async fn unread_count(db: &Db) -> anyhow::Result<i64> {
    repo::notifications::count(&db.read, Filter::Unread).await
}

/// Mark one notification read; returns its link (`None` when it has none
/// or does not exist).
pub async fn mark_read(db: &Db, id: i64) -> anyhow::Result<Option<String>> {
    let row = repo::notifications::mark_read(&db.write, id).await?;
    Ok(row.and_then(|row| NotificationView::from(row).link))
}

/// Mark every notification read; returns how many changed.
pub async fn mark_all_read(db: &Db) -> anyhow::Result<u64> {
    repo::notifications::mark_all_read(&db.write).await
}

/// Delete notifications created before `cutoff`, with their deliveries.
pub async fn purge_older_than(db: &Db, cutoff: jiff::Timestamp) -> anyhow::Result<u64> {
    repo::notifications::delete_older_than(&db.write, &db::timestamp(cutoff)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_keys_by_kind() {
        assert_eq!(
            text_key("disk.level", &json!({"level": "ok"})),
            "notif.disk.ok"
        );
        assert_eq!(
            text_key("disk.level", &json!({"level": "critical"})),
            "notif.disk.warning"
        );
        assert_eq!(
            text_key("cleanup.finished", &json!({"status": "failed"})),
            "notif.cleanup_failed"
        );
        assert_eq!(
            text_key("cleanup.finished", &json!({"status": "done"})),
            "notif.cleanup_done"
        );
        assert_eq!(text_key("nope", &json!({})), "notif.unknown");
    }

    #[test]
    fn links_by_kind() {
        assert_eq!(
            link("post.scheduled_published", &json!({"id": 7})).as_deref(),
            Some("/admin/posts/7/edit")
        );
        assert_eq!(link("post.scheduled_published", &json!({})), None);
        assert_eq!(
            link("update.available", &json!({})).as_deref(),
            Some("/admin/settings/system")
        );
    }
}
