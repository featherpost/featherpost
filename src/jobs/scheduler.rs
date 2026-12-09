//! Publishes scheduled posts when their time comes.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{MissedTickBehavior, interval};

use crate::db::Db;
use crate::page_cache::PageCache;
use crate::services::{self, ServiceError};

/// How often the scheduler looks for due posts.
const PERIOD: Duration = Duration::from_secs(60);

/// Publish every scheduled post due at `now`; drop the page cache when at
/// least one was published. Returns how many.
pub async fn tick(db: &Db, pages: &PageCache, now: jiff::Timestamp) -> Result<usize, ServiceError> {
    let ids = services::posts::publish_due(db, now).await?;
    if !ids.is_empty() {
        pages.clear();
        tracing::info!(?ids, "scheduled posts published");
    }
    Ok(ids.len())
}

/// Tick at start, then every minute, until `shutdown` turns true (or its
/// sender is dropped). A failed tick is logged and the loop goes on.
pub fn spawn(
    db: Db,
    pages: Arc<PageCache>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = interval(PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    if let Err(err) = tick(&db, &pages, jiff::Timestamp::now()).await {
                        tracing::error!(%err, "scheduler tick failed");
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}
