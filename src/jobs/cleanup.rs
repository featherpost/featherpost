//! The cleanup runner: works through the `running` cleanup run, one item
//! at a time, storing the progress after each; then ends the run (audit,
//! notification, page cache) and refreshes the storage snapshot.
//!
//! Woken when a run is started; it also looks once at start and every
//! minute, in case a wake-up was missed.
//!
//! The run must never keep the app-wide lock by accident:
//! - each item runs in its own task, so a panic becomes that item's error
//!   and the run ends `failed`;
//! - when storing the progress or the end fails, one more attempt marks
//!   the row `failed`;
//! - on shutdown the runner stops between items and leaves the row
//!   `running`; the next start marks it `interrupted`.

use std::future::Future;
use std::time::Duration;

use tokio::sync::watch;

use crate::jobs::storage;
use crate::services::cleanup::{self, Claimed, CleanupSource, Outcome, Tool};

/// Time between looks when nothing wakes the runner.
const PERIOD: Duration = Duration::from_secs(60);

/// Run the running run to its end, if there is one; returns its id.
///
/// An item that fails (or panics) ends the run `failed` with the error;
/// the items before it stay done. The snapshot refresh after the run is
/// logged when it fails, and does not change the run's result.
pub async fn run_pending<S: CleanupSource + Clone + 'static>(
    state: &S,
) -> anyhow::Result<Option<i64>> {
    run_with(
        state,
        None,
        |state: S, tool, actor, key: String| async move {
            cleanup::run_one(&state, tool, &key, actor).await
        },
    )
    .await
}

/// [`run_pending`] with the step that acts on one item (given the run's
/// starter), and a shutdown
/// signal checked between items (stopping leaves the row `running`).
async fn run_with<S, F, Fut>(
    state: &S,
    stop: Option<&watch::Receiver<bool>>,
    step: F,
) -> anyhow::Result<Option<i64>>
where
    S: CleanupSource + Clone + 'static,
    F: Fn(S, Tool, Option<i64>, String) -> Fut,
    Fut: Future<Output = anyhow::Result<Outcome>> + Send + 'static,
{
    let db = state.cleanup_parts().db.clone();
    let Some(mut run) = cleanup::claim(&db).await? else {
        return Ok(None);
    };
    let error = match work(state, &mut run, stop, &step).await {
        Ok(Worked::Stopped) => {
            tracing::info!(run = run.id, "cleanup: stopped for shutdown");
            bump_backup_counter(&db, &run).await;
            return Ok(Some(run.id));
        }
        Ok(Worked::All) => None,
        Ok(Worked::ItemFailed(error)) => Some(error),
        Err(err) => {
            bump_backup_counter(&db, &run).await;
            close(&db, &run, &err).await;
            return Err(err);
        }
    };
    if let Err(err) = cleanup::finish(state, &run, error.as_deref()).await {
        bump_backup_counter(&db, &run).await;
        close(&db, &run, &err).await;
        return Err(err);
    }
    bump_backup_counter(&db, &run).await;
    if let Err(err) = storage::tick(state).await {
        tracing::warn!(error = %format!("{err:#}"), "cleanup: refreshing the storage snapshot failed");
    }
    Ok(Some(run.id))
}

/// Items done may have removed files without a row change, which the backup
/// counter's triggers cannot see: count the run as a change, however it
/// ended.
async fn bump_backup_counter(db: &crate::db::Db, run: &Claimed) {
    if run.done > 0
        && let Err(err) = crate::services::backup::note_change(db).await
    {
        tracing::warn!(error = %format!("{err:#}"), "cleanup: cannot bump the backup counter");
    }
}

/// How [`work`] ended.
enum Worked {
    /// Every item was handled.
    All,
    /// An item failed (or panicked): the run ends `failed` with this text
    /// (a failure code or plain text, `cleanup::failure_text`).
    ItemFailed(String),
    /// The shutdown signal stopped it between items.
    Stopped,
}

/// Act on the remaining items; an error means the progress could not be
/// stored.
async fn work<S, F, Fut>(
    state: &S,
    run: &mut Claimed,
    stop: Option<&watch::Receiver<bool>>,
    step: &F,
) -> anyhow::Result<Worked>
where
    S: CleanupSource + Clone + 'static,
    F: Fn(S, Tool, Option<i64>, String) -> Fut,
    Fut: Future<Output = anyhow::Result<Outcome>> + Send + 'static,
{
    let db = state.cleanup_parts().db.clone();
    let keys: Vec<String> = run.remaining().to_vec();
    for key in keys {
        if stop.is_some_and(|stop| *stop.borrow()) {
            return Ok(Worked::Stopped);
        }
        // In its own task: a panic is this item's error, not the runner's end.
        let item = tokio::spawn(step(state.clone(), run.tool, run.started_by, key)).await;
        let outcome = match item {
            Ok(outcome) => outcome,
            Err(join) if join.is_panic() => Err(anyhow::anyhow!("the item panicked")),
            Err(join) => Err(anyhow::anyhow!("the item was cancelled: {join}")),
        };
        match outcome {
            Ok(outcome) => {
                run.record(outcome);
                cleanup::save_progress(&db, run).await?;
            }
            Err(err) => {
                tracing::warn!(
                    run = run.id,
                    tool = run.tool.code(),
                    error = %format!("{err:#}"),
                    "cleanup: an item failed"
                );
                return Ok(Worked::ItemFailed(cleanup::failure_text(&err)));
            }
        }
    }
    Ok(Worked::All)
}

/// Best effort after the run could not be ended normally: mark the row
/// `failed`, so the tools are not locked until a restart.
async fn close(db: &crate::db::Db, run: &Claimed, err: &anyhow::Error) {
    tracing::warn!(run = run.id, error = %format!("{err:#}"), "cleanup: the run failed");
    if let Err(close) = cleanup::close_failed(db, run.id, &format!("{err:#}")).await {
        tracing::warn!(run = run.id, error = %format!("{close:#}"), "cleanup: cannot close the run");
    }
}

/// Run until `shutdown` turns true (or its sender is dropped): on every
/// wake-up and every minute, finish the running run if there is one. A
/// failure is logged and the next look tries again.
pub fn spawn<S: CleanupSource + Clone + 'static>(
    state: S,
    wake: std::sync::Arc<tokio::sync::Notify>,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let step = |state: S, tool, actor, key: String| async move {
                cleanup::run_one(&state, tool, &key, actor).await
            };
            let turn = run_with(&state, Some(&shutdown), step);
            if let Some(Err(err)) = super::guarded("cleanup", turn).await {
                tracing::warn!(error = %format!("{err:#}"), "cleanup: the run failed");
            }
            if *shutdown.borrow() {
                break;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppState;

    async fn state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_string_lossy().into_owned();
        let cfg = crate::config::Config::from_lookup(|key| match key {
            "DATA_DIR" => Some(data.clone()),
            "SESSION_SECRET" => Some("0123456789abcdef".repeat(4)),
            _ => None,
        })
        .unwrap();
        let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        let state = AppState::start(cfg, db).await.unwrap().with_healthy_disk();
        (dir, state)
    }

    async fn user(state: &AppState) -> crate::services::users::User {
        let id = crate::repo::users::insert(&state.db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        crate::repo::users::find_by_id(&state.db.read, id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn row(state: &AppState, id: i64) -> (String, i64, i64, Option<String>) {
        sqlx::query_as("SELECT status, done, skipped, error FROM cleanup_runs WHERE id = ?")
            .bind(id)
            .fetch_one(&state.db.read)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_panicking_item_fails_the_run_and_releases_the_lock() {
        let (_dir, state) = state().await;
        let actor = user(&state).await;
        let keys = vec!["db".to_string(), "boom".to_string(), "db".to_string()];
        // `start` drops the repeated key: two items, the second panics.
        let id = cleanup::start(&state, &actor, Tool::Vacuum, keys)
            .await
            .unwrap();
        let step = |_: AppState, _: Tool, _: Option<i64>, key: String| async move {
            assert_ne!(key, "boom", "injected panic");
            Ok(Outcome::Done { freed: 7 })
        };
        let ran = run_with(&state, None, step).await.unwrap();
        assert_eq!(ran, Some(id));
        let (status, done, skipped, error) = row(&state, id).await;
        assert_eq!(status, "failed");
        assert_eq!((done, skipped), (1, 0));
        assert_eq!(error.as_deref(), Some("the item panicked"));
        // The lock is released.
        cleanup::start(&state, &actor, Tool::Vacuum, vec!["db".into()])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn shutdown_between_items_leaves_the_run_running() {
        let (_dir, state) = state().await;
        let actor = user(&state).await;
        let id = cleanup::start(&state, &actor, Tool::Vacuum, vec!["db".into()])
            .await
            .unwrap();
        let (tx, rx) = watch::channel(true);
        let step = |_: AppState, _: Tool, _: Option<i64>, _: String| async move {
            Ok::<_, anyhow::Error>(Outcome::Skipped)
        };
        assert_eq!(run_with(&state, Some(&rx), step).await.unwrap(), Some(id));
        drop(tx);
        let (status, done, skipped, _) = row(&state, id).await;
        assert_eq!((status.as_str(), done, skipped), ("running", 0, 0));
    }

    #[tokio::test]
    async fn a_run_that_cannot_be_ended_is_closed_failed() {
        let (_dir, state) = state().await;
        let actor = user(&state).await;
        let id = cleanup::start(&state, &actor, Tool::Vacuum, vec!["db".into()])
            .await
            .unwrap();
        // The notification insert fails, so `finish` cannot commit.
        sqlx::query(
            "CREATE TRIGGER no_notifications BEFORE INSERT ON notifications \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(&state.db.write)
        .await
        .unwrap();
        let step = |_: AppState, _: Tool, _: Option<i64>, _: String| async move {
            Ok::<_, anyhow::Error>(Outcome::Skipped)
        };
        assert!(run_with(&state, None, step).await.is_err());
        let (status, _, skipped, error) = row(&state, id).await;
        assert_eq!(status, "failed");
        assert_eq!(skipped, 1);
        assert!(error.is_some());
        cleanup::start(&state, &actor, Tool::Vacuum, vec!["db".into()])
            .await
            .unwrap();
    }

    async fn seq_after_run(outcome: fn() -> Outcome) -> (i64, i64) {
        let (_dir, state) = state().await;
        let actor = user(&state).await;
        cleanup::start(&state, &actor, Tool::Vacuum, vec!["db".into()])
            .await
            .unwrap();
        let before = crate::repo::backups::content_seq(&state.db.read)
            .await
            .unwrap();
        let step = move |_: AppState, _: Tool, _: Option<i64>, _: String| async move {
            Ok::<_, anyhow::Error>(outcome())
        };
        run_with(&state, None, step).await.unwrap();
        let after = crate::repo::backups::content_seq(&state.db.read)
            .await
            .unwrap();
        (before, after)
    }

    #[tokio::test]
    async fn a_run_that_changed_something_bumps_the_backup_counter() {
        let (before, after) = seq_after_run(|| Outcome::Done { freed: 1 }).await;
        assert_eq!(after, before + 1);
    }

    #[tokio::test]
    async fn a_run_that_changed_nothing_leaves_the_backup_counter() {
        let (before, after) = seq_after_run(|| Outcome::Skipped).await;
        assert_eq!(after, before);
    }

    #[tokio::test]
    async fn a_run_that_fails_to_end_after_work_still_bumps_the_backup_counter() {
        let (_dir, state) = state().await;
        let actor = user(&state).await;
        cleanup::start(&state, &actor, Tool::Vacuum, vec!["db".into()])
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER no_notifications BEFORE INSERT ON notifications \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(&state.db.write)
        .await
        .unwrap();
        let before = crate::repo::backups::content_seq(&state.db.read)
            .await
            .unwrap();
        let step = |_: AppState, _: Tool, _: Option<i64>, _: String| async move {
            Ok::<_, anyhow::Error>(Outcome::Done { freed: 1 })
        };
        assert!(run_with(&state, None, step).await.is_err());
        let after = crate::repo::backups::content_seq(&state.db.read)
            .await
            .unwrap();
        assert_eq!(after, before + 1);
    }
}
