//! The notification page: tabs, pages, read state, and how long
//! notifications are kept.

use serde_json::Value;

use super::{Severity, link};
use crate::db::{self, Db};
use crate::repo;
use crate::repo::notifications::{Filter, Reader};
use crate::repo::users::User;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::posts::Page;

/// Notifications per page.
pub const PER_PAGE: u32 = 30;
/// How long notifications are kept.
pub const KEEP: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 90);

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
    /// Where it went besides the admin: `(channel, status)` with channel
    /// `email` or `telegram` and status `pending`, `sent` or `failed`.
    /// Empty: shown in the admin only.
    pub deliveries: Vec<(String, String)>,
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
            deliveries: row
                .deliveries
                .as_deref()
                .unwrap_or_default()
                .split(',')
                .filter_map(|d| d.split_once(':'))
                .map(|(channel, status)| (channel.to_string(), status.to_string()))
                .collect(),
        }
    }
}

/// Whose notifications `actor` sees: their own, and for administrators
/// also system notices and every post notice.
fn reader(actor: &User) -> Reader {
    Reader {
        user_id: actor.id,
        admin: access::can(actor, Perm::SystemNotices),
    }
}

/// One page of a tab of what `actor` sees, newest first. `page` starts at 1.
pub async fn list(
    db: &Db,
    actor: &User,
    tab: Tab,
    page: u32,
) -> anyhow::Result<Page<NotificationView>> {
    let page = page.max(1);
    let filter = tab.filter();
    let reader = reader(actor);
    let total = repo::notifications::count(&db.read, reader, filter).await?;
    let offset = i64::from(page - 1) * i64::from(PER_PAGE);
    let rows =
        repo::notifications::list(&db.read, reader, filter, i64::from(PER_PAGE), offset).await?;
    Ok(Page {
        items: rows.into_iter().map(NotificationView::from).collect(),
        total,
        page,
        per_page: PER_PAGE,
    })
}

/// How many notifications `actor` sees are unread.
pub async fn unread_count(db: &Db, actor: &User) -> Result<i64, crate::services::ServiceError> {
    Ok(repo::notifications::count(&db.read, reader(actor), Filter::Unread).await?)
}

/// Mark one notification read; returns its link (`None` when it has none,
/// does not exist or is not one `actor` sees, which is left unchanged).
/// The read state is on the notification, shared by everyone who sees it.
pub async fn mark_read(
    db: &Db,
    actor: &User,
    id: i64,
) -> Result<Option<String>, crate::services::ServiceError> {
    let row = repo::notifications::mark_read(&db.write, reader(actor), id).await?;
    Ok(row.and_then(|row| NotificationView::from(row).link))
}

/// Mark every notification `actor` sees read; returns how many changed.
pub async fn mark_all_read(db: &Db, actor: &User) -> Result<u64, crate::services::ServiceError> {
    Ok(repo::notifications::mark_all_read(&db.write, reader(actor)).await?)
}

/// Delete notifications created before `cutoff`, with their deliveries.
pub async fn purge_older_than(db: &Db, cutoff: jiff::Timestamp) -> anyhow::Result<u64> {
    repo::notifications::delete_older_than(&db.write, &db::timestamp(cutoff)).await
}
