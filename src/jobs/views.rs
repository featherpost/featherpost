//! Writes the page views counted in memory (`services::views`) to the
//! database once a minute.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::db::Db;
use crate::services::views::{self, Views};

/// Time between writes: what a crash can lose.
const PERIOD: Duration = Duration::from_secs(60);

/// Write every minute until `shutdown` turns true (or its sender is
/// dropped). The views of the last requests are written by `fpost serve`
/// once the server has stopped answering. A failed write is logged and its
/// views go with the next one.
pub fn spawn(
    db: Db,
    counter: Arc<Views>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = interval_at(Instant::now() + PERIOD, PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    let turn = views::flush(&db, &counter, jiff::Timestamp::now());
                    if let Some(Err(err)) = super::guarded("views", turn).await {
                        tracing::warn!(%err, "page views could not be written, trying again later");
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}
