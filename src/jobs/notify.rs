//! The notification sender: delivers queued email and Telegram messages,
//! one at a time, oldest first, with retries after 1 min, 5 min, 30 min,
//! 2 h and 6 h; `failed` after 6 attempts. Runs in its own task, so a slow
//! or unreachable server never holds up a request or another job.

use std::time::Duration;

use tokio::time::{MissedTickBehavior, interval};

use crate::services::notifications::{self, NotifySource};

/// Time between runs when nothing wakes the sender.
const PERIOD: Duration = Duration::from_secs(60);

/// Send every delivery due at `now`, one at a time, oldest first; returns
/// how many were attempted.
pub async fn deliver_due(state: &impl NotifySource, now: jiff::Timestamp) -> anyhow::Result<u32> {
    let parts = state.notify_parts();
    let mut attempted = 0;
    while notifications::deliver_next(&parts, now).await? {
        attempted += 1;
    }
    Ok(attempted)
}

/// Run on every wake (after a commit that queued deliveries) and every
/// 60 s, until `shutdown` turns true (or its sender is dropped). A send cut
/// off by the shutdown stays pending and is tried again at the next start.
pub fn spawn<S: NotifySource + Send + Sync + 'static>(
    state: S,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = interval(PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let parts = state.notify_parts();
            tokio::select! {
                _ = timer.tick() => {}
                () = parts.wake.notified() => {}
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                    continue;
                }
            }
            tokio::select! {
                result = super::guarded("notify", deliver_due(&state, jiff::Timestamp::now())) => {
                    if let Some(Err(err)) = result {
                        tracing::warn!(error = %format!("{err:#}"), "notifications: delivery failed");
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}
