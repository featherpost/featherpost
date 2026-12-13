//! The numbers `/metrics` reports that come from the database.

use crate::db::Db;
use crate::repo;
use crate::services::ServiceError;

/// Counts read for one scrape.
#[derive(Debug, Default, PartialEq)]
pub struct Counts {
    /// Email and Telegram deliveries still waiting.
    pub pending_deliveries: i64,
    /// Images still waiting for the media job.
    pub pending_media: i64,
    /// When the newest successful backup finished (unix seconds), if any.
    pub last_backup_success: Option<i64>,
}

/// Read the counts (three small queries on the read pool).
pub async fn counts(db: &Db) -> Result<Counts, ServiceError> {
    let last = repo::backups::last_success(&db.read).await?;
    let last_backup_success = last
        .and_then(|run| run.finished_at.or(Some(run.started_at)))
        .and_then(|at| at.parse::<jiff::Timestamp>().ok())
        .map(|at| at.as_second());
    Ok(Counts {
        pending_deliveries: repo::notifications::pending_deliveries(&db.read).await?,
        pending_media: repo::media::pending_count(&db.read).await?,
        last_backup_success,
    })
}
