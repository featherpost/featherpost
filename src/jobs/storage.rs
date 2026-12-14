//! The storage monitor: reads the data disk 30 s after start and then
//! every 10 minutes, and what the blog's files take (the folder walks) on
//! the first run and then every hour; keeps the snapshot and runs the
//! disk alert rule.

use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::services::notifications;
use crate::services::storage::{self, Snapshot, StorageSource};

/// Time between runs.
const PERIOD: Duration = Duration::from_secs(600);
/// Every how many runs the folders are walked (the others read the disk).
const WALK_EVERY: u32 = 6;
/// Wait before the first run, so start-up work finishes first.
const FIRST_DELAY: Duration = Duration::from_secs(30);

/// One run: measure, store the snapshot (memory and setting), then run
/// the disk alert rule.
pub async fn tick(state: &impl StorageSource) -> anyhow::Result<Snapshot> {
    run(state, true).await
}

/// One run, walking the folders only when `walk` is set.
async fn run(state: &impl StorageSource, walk: bool) -> anyhow::Result<Snapshot> {
    let parts = state.storage_parts();
    let snap = if walk {
        storage::measure(&parts).await?
    } else {
        storage::measure_disk(&parts).await?
    };
    storage::store(&parts, snap.clone()).await?;
    let channels = notifications::channels(parts.db, parts.senders).await?;
    storage::evaluate_alert(&parts, channels, snap.level, snap.disk).await?;
    Ok(snap)
}

/// Run every 10 minutes, the first time 30 s after start, until `shutdown`
/// turns true (or its sender is dropped); every [`WALK_EVERY`]th run, the
/// first included, walks the folders. A failed run is logged and the next
/// one tries again (a failed walk at the next run).
pub fn spawn<S: StorageSource + Send + Sync + 'static>(
    state: S,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = interval_at(Instant::now() + FIRST_DELAY, PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut since_walk = WALK_EVERY;
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    let walk = since_walk >= WALK_EVERY;
                    match super::guarded("storage", run(&state, walk)).await {
                        Some(Ok(_)) if walk => since_walk = 1,
                        Some(Ok(_)) => since_walk += 1,
                        Some(Err(err)) => {
                            tracing::warn!(error = %format!("{err:#}"), "storage: measuring failed");
                        }
                        None => {}
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}
