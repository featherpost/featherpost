//! Writes the page views counted in memory (`services::views`) to the
//! database once a minute.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::db::Db;
use crate::services::views::{self, Views};

/// Time between writes: what a crash can lose.
pub const PERIOD: Duration = Duration::from_secs(60);

/// Write every `every` ([`PERIOD`]) until `shutdown` turns true (or its sender is
/// dropped). [`write_last`] writes the views of the last requests. A failed write is logged and its
/// views go with the next one.
pub fn spawn(
    db: Db,
    counter: Arc<Views>,
    every: Duration,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = interval_at(Instant::now() + every, every);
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

/// Write what is still counted once the server has stopped answering,
/// giving up at `deadline`. A failure is only logged: nothing can be done
/// about it while stopping.
pub async fn write_last(db: &Db, counter: &Views, deadline: Instant) {
    let last = views::flush(db, counter, jiff::Timestamp::now());
    match tokio::time::timeout_at(deadline, last).await {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => tracing::warn!(%err, "the last page views could not be written"),
        Err(_) => tracing::warn!("the last page views were not written in time"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn written(db: &Db) -> i64 {
        sqlx::query_scalar("SELECT COALESCE(SUM(views), 0) FROM site_views")
            .fetch_one(&db.read)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_job_writes_and_stops_and_the_last_views_follow() {
        let (_dir, db) = crate::db::test_db().await;
        let counter = Arc::new(Views::default());
        counter.record(None, None);
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let job = spawn(
            db.clone(),
            counter.clone(),
            Duration::from_millis(5),
            stopped,
        );
        let wait = async {
            while written(&db).await == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .expect("the job never wrote");
        stop.send(true).unwrap();
        job.await.unwrap();
        counter.record(None, None);
        write_last(&db, &counter, Instant::now() + Duration::from_secs(30)).await;
        assert_eq!(written(&db).await, 2);
    }
}
