//! Numbers and recent posts for the admin dashboard.

use jiff::civil::Time;

use crate::db::{self, Db};
use crate::repo;
use crate::repo::users::User;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::backup::{self, BackupParts, Destination};
use crate::services::posts::{AuthorFilter, PostListItem};
use crate::services::storage::{Level, Snapshot};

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
    /// The disk, from the cached snapshot; `None` before the first reading.
    pub storage: Option<StorageTile>,
}

/// The disk numbers the dashboard, the sidebar and the phone menu show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct StorageTile {
    /// Whole percent used (floored).
    pub percent: u8,
    pub used: u64,
    pub total: u64,
    pub free: u64,
    pub level: Level,
}

impl StorageTile {
    pub fn from_snapshot(snap: &Snapshot) -> Self {
        Self {
            percent: snap.disk.percent(),
            used: snap.disk.used,
            total: snap.disk.total,
            free: snap.disk.free,
            level: snap.level,
        }
    }
}

/// The dashboard data `actor` sees: post numbers and recent posts of
/// everybody for those who see every post, else their own; the disk only
/// for those who manage storage. "This month" starts at midnight on the
/// first day of `now`'s month in the site time zone `tz`. `snapshot` is
/// the cached disk reading (no I/O here).
pub async fn overview(
    db: &Db,
    actor: &User,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
    snapshot: Option<&Snapshot>,
) -> Result<Overview, ServiceError> {
    let first = tz
        .to_datetime(now)
        .date()
        .first_of_month()
        .to_datetime(Time::midnight());
    let month_start = tz.to_timestamp(first).map_err(anyhow::Error::from)?;
    let author_id = AuthorFilter::Any.author_id(actor);
    let counts = repo::posts::status_counts(
        &db.read,
        &db::timestamp(month_start),
        author_id,
        access::can(actor, Perm::BlogManage),
    )
    .await?;
    let recent = repo::posts::recent(&db.read, author_id, RECENT_POSTS).await?;
    Ok(Overview {
        published: counts.published,
        published_this_month: counts.published_this_month,
        drafts: counts.drafts,
        scheduled: counts.scheduled,
        next_scheduled_at: counts.next_scheduled_at,
        trash: counts.trash,
        recent,
        storage: snapshot
            .filter(|_| access::can(actor, Perm::StorageManage))
            .map(StorageTile::from_snapshot),
    })
}

/// The "Latest backup" tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupTile {
    /// `None`: no usable place to back up to (the red "not backed up").
    pub destination: Option<Destination>,
    pub last_success_at: Option<jiff::Timestamp>,
    /// When the newest finished backup started, if it failed.
    pub failed_at: Option<jiff::Timestamp>,
    pub next_run_at: Option<jiff::Timestamp>,
}

/// The backup tile at `now`.
pub async fn backup_tile(
    parts: &BackupParts<'_>,
    now: jiff::Timestamp,
) -> anyhow::Result<BackupTile> {
    let status = backup::status(parts, now, None).await?;
    Ok(BackupTile {
        destination: status.destination,
        last_success_at: status.last_success_at,
        failed_at: status
            .last_failed
            .and_then(|run| run.started_at.parse().ok()),
        next_run_at: status.next_run_at,
    })
}
