//! What the admin shows about backups.

use std::sync::atomic::Ordering;

use jiff::Timestamp;
use jiff::civil::Time;

use super::destinations::{drive_token, pick, sync_configured, usable_with};
use super::{
    BackupParts, Destination, LAST_CHECK_AT_KEY, LAST_CHECK_OK_KEY, LAST_SUCCESS_AT_KEY, schedule,
    settings,
};
use crate::config::DeployMode;
use crate::repo;
use crate::repo::backups::RunRow;
use crate::services::http_client::is_loopback_host;

/// What the admin shows about backups (Settings › Backup, the Storage
/// card, the history summary, the dashboard tile).
#[derive(Debug)]
pub struct Status {
    /// The destination in use ([`super::active`]).
    pub destination: Option<Destination>,
    /// The Google account Drive is connected to.
    pub connected_email: Option<String>,
    pub encrypted: bool,
    pub every_hours: u8,
    pub start: Time,
    pub keep: u16,
    pub last_success_at: Option<Timestamp>,
    /// Bytes the last successful run sent.
    pub last_success_bytes: i64,
    /// `None` while no destination is usable.
    pub next_run_at: Option<Timestamp>,
    /// When the last restore check ran (stored timestamp) and whether it
    /// passed.
    pub last_check: Option<(String, bool)>,
    /// The newest finished backup run, when it failed.
    pub last_failed: Option<RunRow>,
    /// The run in progress and the bytes it has sent.
    pub running: Option<(RunRow, u64)>,
    /// Bytes this blog holds at the destination.
    pub remote_bytes: i64,
    /// Backups (manifests) kept at the destination.
    pub backups_kept: i64,
    pub s3_configured: bool,
    pub google_configured: bool,
    /// Whether Google can redirect back here: always in a public mode;
    /// locally only when the admin is opened on a loopback host.
    pub drive_redirect_ok: bool,
}

/// The backup status at `now`. `host` is the request's `Host`, for
/// [`Status::drive_redirect_ok`] in local mode.
pub async fn status(
    parts: &BackupParts<'_>,
    now: Timestamp,
    host: Option<&str>,
) -> anyhow::Result<Status> {
    let token = drive_token(parts.cfg);
    let usable = usable_with(parts.cfg, token.is_some());
    sync_configured(parts.db, !usable.is_empty(), now).await?;
    let chosen = settings(parts.db).await?;
    let destination = pick(chosen.destination, &usable);
    let read = &parts.db.read;

    let next_run_at = match destination {
        Some(_) => {
            let site = crate::services::settings::site(parts.db).await?;
            Some(schedule::next_slot(
                now,
                &site.timezone,
                chosen.every_hours,
                chosen.start,
            ))
        }
        None => None,
    };
    let (last_success_at, last_success_bytes) = match repo::backups::last_success(read).await? {
        Some(run) => (
            run.finished_at.as_deref().and_then(|t| t.parse().ok()),
            run.bytes_sent,
        ),
        // Runs are purged after 90 days; the setting stays.
        None => {
            let at: Option<String> = repo::settings::get(read, LAST_SUCCESS_AT_KEY).await?;
            (at.and_then(|t| t.parse().ok()), 0)
        }
    };
    let check_at: Option<String> = repo::settings::get(read, LAST_CHECK_AT_KEY).await?;
    let check_ok: Option<bool> = repo::settings::get(read, LAST_CHECK_OK_KEY).await?;
    let last_failed = repo::backups::last_finished_backup(read)
        .await?
        .filter(|run| run.status == "failed");
    let running = repo::backups::running_run(read)
        .await?
        .map(|run| (run, parts.progress.load(Ordering::Relaxed)));
    let (remote_bytes, backups_kept) = match destination {
        Some(d) => (
            repo::backups::remote_bytes(read, d.code()).await?,
            repo::backups::count_objects(read, d.code(), "manifest").await?,
        ),
        None => (0, 0),
    };
    Ok(Status {
        destination,
        connected_email: token.map(|t| t.email),
        encrypted: parts.cfg.backup.passphrase.is_some(),
        every_hours: chosen.every_hours,
        start: chosen.start,
        keep: chosen.keep,
        last_success_at,
        last_success_bytes,
        next_run_at,
        last_check: check_at.map(|at| (at, check_ok.unwrap_or(false))),
        last_failed,
        running,
        remote_bytes,
        backups_kept,
        s3_configured: parts.cfg.backup.s3.is_some(),
        google_configured: parts.cfg.google.is_some(),
        drive_redirect_ok: parts.cfg.mode != DeployMode::Local
            || host.is_some_and(is_loopback_host),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::backup::test_support::{S3_VARS, app_state};

    #[tokio::test]
    async fn status_reports_schedule_runs_and_redirect() {
        let (_dir, state) = app_state(S3_VARS).await;
        let parts = state.backup_parts();
        let now: Timestamp = "2026-12-12T10:00:00Z".parse().unwrap();
        let s = status(&parts, now, Some("localhost:3000")).await.unwrap();
        assert_eq!(s.destination, Some(Destination::S3));
        assert!(s.s3_configured && !s.google_configured && !s.encrypted);
        assert_eq!(s.next_run_at, Some("2026-12-12T15:00:00Z".parse().unwrap()));
        assert!(s.last_success_at.is_none() && s.last_failed.is_none());
        assert!(s.running.is_none() && s.last_check.is_none());
        assert!(s.drive_redirect_ok);
        for host in ["127.0.0.1", "[::1]:8080", "LOCALHOST"] {
            assert!(
                status(&parts, now, Some(host))
                    .await
                    .unwrap()
                    .drive_redirect_ok,
                "{host}"
            );
        }
        for host in [
            Some("blog.example.com"),
            Some("localhost.evil.com"),
            Some("[::1]evil"),
            None,
        ] {
            assert!(
                !status(&parts, now, host).await.unwrap().drive_redirect_ok,
                "{host:?}"
            );
        }

        let ok = repo::backups::insert_run(&state.db.write, "scheduled", "s3", None)
            .await
            .unwrap()
            .unwrap();
        let counts = repo::backups::RunCounts {
            bytes_sent: 1234,
            ..Default::default()
        };
        repo::backups::finish_run(&state.db.write, ok, "success", &counts, Some("st"), None)
            .await
            .unwrap();
        let failed = repo::backups::insert_run(&state.db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        repo::backups::finish_run(
            &state.db.write,
            failed,
            "failed",
            &Default::default(),
            None,
            Some("network"),
        )
        .await
        .unwrap();
        repo::backups::insert_run(&state.db.write, "scheduled", "s3", None)
            .await
            .unwrap();
        state.backup_progress.store(42, Ordering::Relaxed);
        repo::settings::set(
            &state.db.write,
            LAST_CHECK_AT_KEY,
            "2026-12-11T03:05:00.000Z",
        )
        .await
        .unwrap();
        repo::settings::set(&state.db.write, LAST_CHECK_OK_KEY, &true)
            .await
            .unwrap();
        let s = status(&parts, now, None).await.unwrap();
        assert!(s.last_success_at.is_some());
        assert_eq!(s.last_success_bytes, 1234);
        assert_eq!(s.last_failed.unwrap().id, failed);
        assert_eq!(s.running.map(|(_, sent)| sent), Some(42));
        assert_eq!(
            s.last_check,
            Some(("2026-12-11T03:05:00.000Z".to_string(), true))
        );

        // Nothing usable: no next run.
        let (_dir, bare) = app_state(&[
            ("DEPLOY_MODE", "single"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("SESSION_SECRET", "0123456789abcdef0123456789abcdef"),
        ])
        .await;
        let s = status(&bare.backup_parts(), now, None).await.unwrap();
        assert_eq!(s.destination, None);
        assert_eq!(s.next_run_at, None);
        assert!(s.drive_redirect_ok);
    }
}
