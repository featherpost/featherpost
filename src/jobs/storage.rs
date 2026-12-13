//! The storage monitor: reads the data disk and what the blog's files take,
//! 30 s after start and then every 10 minutes, keeps the snapshot and
//! runs the disk alert rule.

use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::services::notifications;
use crate::services::storage::{self, Snapshot, StorageSource};

/// Time between runs.
const PERIOD: Duration = Duration::from_secs(600);
/// Wait before the first run, so start-up work finishes first.
const FIRST_DELAY: Duration = Duration::from_secs(30);

/// One run: measure, store the snapshot (memory and setting), then run
/// the disk alert rule.
pub async fn tick(state: &impl StorageSource) -> anyhow::Result<Snapshot> {
    let parts = state.storage_parts();
    let snap = storage::measure(&parts).await?;
    storage::store(&parts, snap.clone()).await?;
    let channels = notifications::channels(parts.db, parts.senders).await?;
    storage::evaluate_alert(&parts, channels, snap.level, snap.disk).await?;
    Ok(snap)
}

/// Run every 10 minutes, the first time 30 s after start, until `shutdown`
/// turns true (or its sender is dropped). A failed run is logged and the
/// next one tries again.
pub fn spawn<S: StorageSource + Send + Sync + 'static>(
    state: S,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = interval_at(Instant::now() + FIRST_DELAY, PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    if let Some(Err(err)) = super::guarded("storage", tick(&state)).await {
                        tracing::warn!(error = %format!("{err:#}"), "storage: measuring failed");
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}
