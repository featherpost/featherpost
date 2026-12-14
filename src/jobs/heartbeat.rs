//! The heartbeat job: half a minute after start, then at every interval,
//! one beat to the monitor (`services::heartbeat`). It runs only when
//! `HEARTBEAT_URL` is set. Nothing is sent at shutdown: the monitor's
//! grace time covers a restart.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::db::Db;
use crate::services::heartbeat::{Pinger, beat};

/// Wait before the first beat, so start-up work finishes first.
const FIRST_DELAY: Duration = Duration::from_secs(30);

/// What the heartbeat job needs.
pub struct Heartbeat {
    /// The database the health check asks.
    pub db: Db,
    /// Where the health check writes its probe file.
    pub tmp_dir: PathBuf,
    /// The check's ping URL (a secret).
    pub url: String,
    /// Time between two beats.
    pub every: Duration,
    /// What sends the beats.
    pub pinger: Arc<dyn Pinger>,
}

/// Beat until `shutdown` turns true (or its sender is dropped).
pub fn spawn(
    heartbeat: Heartbeat,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = interval_at(Instant::now() + FIRST_DELAY, heartbeat.every);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut reachable = true;
        loop {
            tokio::select! {
                _ = timer.tick() => {}
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                    continue;
                }
            }
            tokio::select! {
                _ = super::guarded("heartbeat", tick(&heartbeat, &mut reachable)) => {}
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
            }
        }
    })
}

/// One beat. `reachable` is whether the last beat reached the monitor:
/// the first miss is a warning, the next ones are quiet until a beat gets
/// through again, so a long outage is not one log line per beat.
async fn tick(heartbeat: &Heartbeat, reachable: &mut bool) {
    let report = beat(
        &heartbeat.db,
        heartbeat.tmp_dir.clone(),
        &heartbeat.url,
        &*heartbeat.pinger,
    )
    .await;
    if let Err(problem) = report.health {
        tracing::warn!(reason = problem.as_str(), "heartbeat: reporting a failure");
    }
    match report.delivered {
        Ok(()) => {
            if !*reachable {
                tracing::info!("heartbeat: the monitor is reached again");
            }
            *reachable = true;
        }
        Err(err) => {
            if *reachable {
                tracing::warn!(error = %err, "heartbeat: the monitor cannot be reached");
            } else {
                tracing::debug!(error = %err, "heartbeat: the monitor still cannot be reached");
            }
            *reachable = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::services::senders::BoxFuture;

    /// Records each beat; answers with `fail` when set.
    #[derive(Default)]
    struct Fake {
        sent: Mutex<Vec<(String, String)>>,
        fail: Mutex<Option<String>>,
    }

    impl Pinger for Fake {
        fn ping<'a>(&'a self, url: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), String>> {
            self.sent
                .lock()
                .unwrap()
                .push((url.to_string(), body.to_string()));
            let answer = self.fail.lock().unwrap().clone();
            Box::pin(async move { answer.map_or(Ok(()), Err) })
        }
    }

    async fn heartbeat_with(fake: Arc<Fake>, tmp_dir: PathBuf) -> (tempfile::TempDir, Heartbeat) {
        let (dir, db) = crate::db::test_db().await;
        let tmp_dir = if tmp_dir.as_os_str().is_empty() {
            dir.path().join("tmp")
        } else {
            tmp_dir
        };
        let heartbeat = Heartbeat {
            db,
            tmp_dir,
            url: "https://hc-ping.com/abc".to_string(),
            every: Duration::from_secs(300),
            pinger: fake,
        };
        (dir, heartbeat)
    }

    #[tokio::test]
    async fn a_healthy_server_beats_the_url() {
        let fake = Arc::new(Fake::default());
        let (_dir, heartbeat) = heartbeat_with(fake.clone(), PathBuf::new()).await;
        let mut reachable = true;
        tick(&heartbeat, &mut reachable).await;
        assert!(reachable);
        assert_eq!(
            *fake.sent.lock().unwrap(),
            [("https://hc-ping.com/abc".to_string(), "ok".to_string())]
        );
    }

    #[tokio::test]
    async fn a_broken_disk_beats_the_fail_url() {
        let fake = Arc::new(Fake::default());
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let (_dir, heartbeat) = heartbeat_with(fake.clone(), blocked.path().to_path_buf()).await;
        let mut reachable = true;
        tick(&heartbeat, &mut reachable).await;
        assert_eq!(
            *fake.sent.lock().unwrap(),
            [(
                "https://hc-ping.com/abc/fail".to_string(),
                "disk".to_string()
            )]
        );
    }

    #[tokio::test]
    async fn an_unreachable_monitor_is_tracked_and_recovers() {
        let fake = Arc::new(Fake::default());
        *fake.fail.lock().unwrap() = Some("connection refused".to_string());
        let (_dir, heartbeat) = heartbeat_with(fake.clone(), PathBuf::new()).await;
        let mut reachable = true;
        tick(&heartbeat, &mut reachable).await;
        assert!(!reachable);
        tick(&heartbeat, &mut reachable).await;
        assert!(!reachable);
        *fake.fail.lock().unwrap() = None;
        tick(&heartbeat, &mut reachable).await;
        assert!(reachable);
        assert_eq!(fake.sent.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn the_job_stops_on_shutdown() {
        let fake = Arc::new(Fake::default());
        let (_dir, heartbeat) = heartbeat_with(fake, PathBuf::new()).await;
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let job = spawn(heartbeat, stop_rx);
        stop_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(5), job)
            .await
            .expect("the job stops")
            .unwrap();
    }
}
