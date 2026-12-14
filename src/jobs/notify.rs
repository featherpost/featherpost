//! The notification sender: delivers queued email and Telegram messages,
//! one at a time, oldest first, with retries after 1 min, 5 min, 30 min,
//! 2 h and 6 h; `failed` after 6 attempts. Runs in its own task, so a slow
//! or unreachable server never holds up a request or another job.

use std::time::Duration;

use tokio::time::{MissedTickBehavior, interval};

use crate::services::notifications::{self, NotifySource};

/// Time between runs when nothing wakes the sender.
const PERIOD: Duration = Duration::from_secs(60);

/// How long a send in progress may still run after the stop signal.
pub const SEND_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Send every delivery due at `now`, one at a time, oldest first; returns
/// how many were attempted.
pub async fn deliver_due(state: &impl NotifySource, now: jiff::Timestamp) -> anyhow::Result<u32> {
    deliver_until(state, now, None).await
}

/// [`deliver_due`], stopping between two deliveries once `stop` is true:
/// a send is never cut off half-way, which would leave a message that went
/// out recorded as pending, to be sent again.
async fn deliver_until(
    state: &impl NotifySource,
    now: jiff::Timestamp,
    stop: Option<&tokio::sync::watch::Receiver<bool>>,
) -> anyhow::Result<u32> {
    let parts = state.notify_parts();
    let mut attempted = 0;
    while !stop.is_some_and(|stop| *stop.borrow())
        && notifications::deliver_next(&parts, now).await?
    {
        attempted += 1;
    }
    Ok(attempted)
}

/// Run on every wake (after a commit that queued deliveries) and every
/// 60 s, until `shutdown` turns true (or its sender is dropped). A send in
/// progress gets [`SEND_GRACE`] to finish; one cut off stays pending and is
/// tried again at the next start, with the same email Message-ID.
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
            let stop = shutdown.clone();
            let delivering = deliver_until(&state, jiff::Timestamp::now(), Some(&stop));
            let mut stopping = shutdown.clone();
            tokio::select! {
                result = super::guarded("notify", delivering) => {
                    if let Some(Err(err)) = result {
                        tracing::warn!(error = %format!("{err:#}"), "notifications: delivery failed");
                    }
                }
                // A send in progress gets SEND_GRACE to finish once the
                // stop comes, inside the server's shutdown deadline.
                () = async {
                    // An error means the sender is gone: stopping either way.
                    let _ = stopping.wait_for(|stop| *stop).await;
                    tokio::time::sleep(SEND_GRACE).await;
                } => {
                    tracing::warn!("notifications: a send was cut off by the shutdown");
                }
            }
            if *shutdown.borrow() {
                break;
            }
        }
    })
}
