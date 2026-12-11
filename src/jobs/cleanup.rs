//! The cleanup runner: works through the `running` cleanup run, one item
//! at a time, storing the progress after each; then ends the run (audit,
//! notification, page cache) and refreshes the storage snapshot.
//!
//! Woken when a run is started; it also looks once at start and every
//! minute, in case a wake-up was missed.

use std::time::Duration;

use crate::jobs::storage;
use crate::services::cleanup::{self, CleanupSource};

/// Time between looks when nothing wakes the runner.
const PERIOD: Duration = Duration::from_secs(60);

/// Run the running run to its end, if there is one; returns its id.
///
/// An item that fails ends the run `failed` with the error; the items
/// before it stay done. The snapshot refresh after the run is logged when
/// it fails, and does not change the run's result.
pub async fn run_pending<S: CleanupSource>(state: &S) -> anyhow::Result<Option<i64>> {
    let db = state.cleanup_parts().db.clone();
    let Some(mut run) = cleanup::claim(&db).await? else {
        return Ok(None);
    };
    let mut error = None;
    let keys: Vec<String> = run.remaining().to_vec();
    for key in keys {
        match cleanup::run_one(state, run.tool, &key).await {
            Ok(outcome) => {
                run.record(outcome);
                cleanup::save_progress(&db, &run).await?;
            }
            Err(err) => {
                tracing::warn!(
                    run = run.id,
                    tool = run.tool.code(),
                    error = %format!("{err:#}"),
                    "cleanup: an item failed"
                );
                error = Some(format!("{err:#}"));
                break;
            }
        }
    }
    cleanup::finish(state, &run, error.as_deref()).await?;
    if let Err(err) = storage::tick(state).await {
        tracing::warn!(error = %format!("{err:#}"), "cleanup: refreshing the storage snapshot failed");
    }
    Ok(Some(run.id))
}

/// Run until `shutdown` turns true (or its sender is dropped): on every
/// wake-up and every minute, finish the running run if there is one. A
/// failure is logged and the next look tries again.
pub fn spawn<S: CleanupSource + Clone + 'static>(
    state: S,
    wake: std::sync::Arc<tokio::sync::Notify>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if let Err(err) = run_pending(&state).await {
                tracing::warn!(error = %format!("{err:#}"), "cleanup: the run failed");
            }
            tokio::select! {
                () = wake.notified() => {}
                () = tokio::time::sleep(PERIOD) => {}
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}
