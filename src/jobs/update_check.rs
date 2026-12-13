//! The update check: every 10 minutes, look whether the daily check is
//! switched on and due, and if so ask GitHub for the latest release
//! (`services::updates`). Switched off, nothing goes out.

use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::services::notifications::NotifySource;
use crate::services::updates;

/// Time between looks.
const PERIOD: Duration = Duration::from_secs(600);
/// Wait before the first look, so start-up work finishes first.
const FIRST_DELAY: Duration = Duration::from_secs(60);

/// One look at `now`: check when the switch is on and the last check is
/// at least a day old. Returns whether a check ran.
pub async fn tick(state: &impl NotifySource, now: jiff::Timestamp) -> anyhow::Result<bool> {
    let parts = state.notify_parts();
    if !updates::due(parts.db, now).await? {
        return Ok(false);
    }
    updates::check(&parts, now).await?;
    Ok(true)
}

/// Look every 10 minutes, the first time a minute after start, until
/// `shutdown` turns true (or its sender is dropped). A check cut off by
/// the shutdown runs again at the next start.
pub fn spawn<S: NotifySource + Send + Sync + 'static>(
    state: S,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = interval_at(Instant::now() + FIRST_DELAY, PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {}
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                    continue;
                }
            }
            tokio::select! {
                result = super::guarded("update_check", tick(&state, jiff::Timestamp::now())) => {
                    if let Some(Err(err)) = result {
                        tracing::warn!(error = %format!("{err:#}"), "update check: failed");
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}
