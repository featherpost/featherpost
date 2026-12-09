//! Numbers and recent posts for the admin dashboard.

use jiff::civil::Time;

use crate::db::{self, Db};
use crate::repo;
use crate::services::ServiceError;
use crate::services::posts::PostListItem;

const RECENT_POSTS: i64 = 5;

/// What the dashboard shows. Trashed posts count only in `trash`.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Overview {
    pub published: i64,
    pub published_this_month: i64,
    pub drafts: i64,
    pub scheduled: i64,
    /// Earliest `published_at` of a scheduled, non-trashed post (RFC 3339 UTC).
    pub next_scheduled_at: Option<String>,
    pub trash: i64,
    /// Five most recently updated non-trashed posts, newest first.
    pub recent: Vec<PostListItem>,
}

/// The dashboard data. "This month" starts at midnight on the first day of
/// `now`'s month in the site time zone `tz`.
pub async fn overview(
    db: &Db,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
) -> Result<Overview, ServiceError> {
    let first = tz
        .to_datetime(now)
        .date()
        .first_of_month()
        .to_datetime(Time::midnight());
    let month_start = tz.to_timestamp(first).map_err(anyhow::Error::from)?;
    let counts = repo::posts::status_counts(&db.read, &db::timestamp(month_start)).await?;
    let recent = repo::posts::recent(&db.read, RECENT_POSTS).await?;
    Ok(Overview {
        published: counts.published,
        published_this_month: counts.published_this_month,
        drafts: counts.drafts,
        scheduled: counts.scheduled,
        next_scheduled_at: counts.next_scheduled_at,
        trash: counts.trash,
        recent,
    })
}
