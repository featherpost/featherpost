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
/// least one was published, or when the year in the site time zone differs
/// from `last_year` (cached footers carry the year). `last_year` is the
/// year seen by the previous tick, `None` before the first. Returns how
/// many posts were published.
pub async fn tick(
    db: &Db,
    pages: &PageCache,
    now: jiff::Timestamp,
    last_year: &mut Option<i16>,
) -> Result<usize, ServiceError> {
    let ids = services::posts::publish_due(db, now).await?;
    if !ids.is_empty() {
        pages.clear();
        tracing::info!(?ids, "scheduled posts published");
    }
    // The posts are already published and the cache cleared; a failed
    // settings read only skips the year check, it does not fail the tick.
    match services::settings::site(db).await {
        Ok(site) => {
            let year = site.timezone.to_datetime(now).year();
            if last_year.is_some_and(|seen| seen != year) {
                pages.clear();
                tracing::info!(year, "new year in the site time zone, page cache cleared");
            }
            *last_year = Some(year);
        }
        Err(err) => {
            tracing::warn!(%err, "could not read site settings for the year check");
        }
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
        let mut last_year = None;
        let mut timer = interval(PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    let turn = tick(&db, &pages, jiff::Timestamp::now(), &mut last_year);
                    if let Some(Err(err)) = super::guarded("scheduler", turn).await {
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
