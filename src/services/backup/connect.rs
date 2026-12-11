//! What the admin does by hand: connect Google Drive (the consent link,
//! then the callback's code), disconnect it, and ask for a backup now.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::json;

use super::remote::drive::{self, DriveToken};
use super::{BackupError, BackupParts, DESTINATION_KEY, Destination, is_loopback_host};
use crate::config::DeployMode;
use crate::repo;
use crate::security::rate_limit::RateLimiter;
use crate::security::tokens;
use crate::services::users::User;

/// The callback's path; Google sends the browser back there.
pub const CALLBACK_PATH: &str = "/admin/settings/backup/drive/callback";
/// One "Back up now" per this long.
pub const RUN_EVERY: Duration = Duration::from_secs(60);
const RUN_KEY: &str = "backup:run";

/// The address Google sends the browser back to: on the admin host
/// (`https`) in a public mode; locally only on a loopback `host`
/// (Google accepts plain `http` there), else `None`.
pub fn redirect_uri(parts: &BackupParts<'_>, host: Option<&str>) -> Option<String> {
    let cfg = parts.cfg;
    let base = match cfg.mode {
        DeployMode::Split => cfg.admin_host.as_deref().map(|h| format!("https://{h}")),
        DeployMode::Single => cfg.public_host.as_deref().map(|h| format!("https://{h}")),
        DeployMode::Local => host
            .filter(|h| is_loopback_host(h))
            .map(|h| format!("http://{h}")),
    }?;
    Some(format!("{base}{CALLBACK_PATH}"))
}

/// The start of a Drive connection: where to send the browser, and what
/// the callback must get back (kept by the caller, signed, for 10 minutes).
pub struct ConnectStart {
    pub url: String,
    pub state: String,
    pub verifier: String,
}

/// Google's consent link for `redirect`, with a fresh state and PKCE pair.
/// `NotConfigured` without the Google client.
pub fn start_connect(parts: &BackupParts<'_>, redirect: &str) -> Result<ConnectStart, BackupError> {
    let client = parts
        .cfg
        .backup
        .google
        .as_ref()
        .ok_or(BackupError::NotConfigured)?;
    let pkce = drive::pkce();
    let state = tokens::random_hex();
    let url = drive::authorize_url(
        parts.drive,
        &client.client_id,
        redirect,
        &state,
        &pkce.challenge,
    );
    Ok(ConnectStart {
        url,
        state,
        verifier: pkce.verifier,
    })
}

/// The callback's second half (the state already checked): trade `code`
/// for the refresh token and email, find or create the folder, write
/// `drive.json`, choose Drive when no destination was chosen, and audit
/// `backup.drive_connected` (the email counted, not stored).
pub async fn finish_connect(
    parts: &BackupParts<'_>,
    actor: &User,
    code: &str,
    verifier: &str,
    redirect: &str,
    now: Timestamp,
) -> Result<(), BackupError> {
    let client = parts
        .cfg
        .backup
        .google
        .clone()
        .ok_or(BackupError::NotConfigured)?;
    let ep = parts.drive.clone();
    let secrets_dir = parts.cfg.secrets_dir();
    let (code, verifier, redirect) = (code.to_owned(), verifier.to_owned(), redirect.to_owned());
    // Blocking calls to Google, then the file: off the async workers.
    tokio::task::spawn_blocking(move || -> Result<(), BackupError> {
        let (refresh, email) = drive::exchange_code(&ep, &client, &code, &verifier, &redirect)?;
        let refresh_text = String::from_utf8_lossy(refresh.expose()).into_owned();
        let access = drive::access_token(&ep, &client, &refresh_text)?;
        let folder_id = drive::find_or_create_folder(&ep, &access)?;
        let token = DriveToken {
            refresh_token: refresh,
            email,
            folder_id,
            connected_at: crate::db::timestamp(now),
        };
        drive::save_token(&secrets_dir, &token).map_err(|err| {
            tracing::error!(err = %format!("{err:#}"), "cannot save the Drive connection");
            BackupError::Io("cannot save the Drive connection".into())
        })
    })
    .await
    .map_err(super::run::internal)??;

    let db = &parts.db.write;
    let mut tx = db.begin().await.map_err(super::run::internal)?;
    let chosen = repo::settings::get::<String>(&mut *tx, DESTINATION_KEY)
        .await
        .map_err(super::run::internal)?
        .and_then(|code| Destination::from_code(&code));
    if chosen.is_none() {
        repo::settings::set(&mut *tx, DESTINATION_KEY, Destination::Drive.code())
            .await
            .map_err(super::run::internal)?;
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "backup.drive_connected",
        Some("settings:backup"),
        &json!({ "email_count": 1 }),
    )
    .await
    .map_err(super::run::internal)?;
    tx.commit().await.map_err(super::run::internal)?;
    super::sync_configured_at(parts, now)
        .await
        .map_err(super::run::internal)?;
    parts.wake.notify_one();
    Ok(())
}

/// Ask Google to forget the refresh token (a failure is ignored), delete
/// `drive.json` and audit `backup.drive_disconnected`. Backups already on
/// Drive stay there.
pub async fn disconnect(parts: &BackupParts<'_>, actor: &User) -> anyhow::Result<()> {
    let ep = parts.drive.clone();
    let secrets_dir = parts.cfg.secrets_dir();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        // An unreadable file is still removed.
        if let Ok(Some(token)) = drive::load_token(&secrets_dir) {
            drive::revoke(&ep, &String::from_utf8_lossy(token.refresh_token.expose()));
        }
        drive::delete_token(&secrets_dir)
    })
    .await??;
    repo::audit::insert(
        &parts.db.write,
        Some(actor.id),
        "backup.drive_disconnected",
        Some("settings:backup"),
        &json!({}),
    )
    .await?;
    super::sync_configured_at(parts, Timestamp::now()).await?;
    parts.wake.notify_one();
    Ok(())
}

/// What "Back up now" did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunRequest {
    /// The job was asked for a run.
    Started,
    /// Asked less than [`RUN_EVERY`] ago.
    TooSoon,
    /// A backup or a cleanup run holds the turn.
    Busy,
    /// No destination is usable.
    NoDestination,
}

impl RunRequest {
    pub fn code(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::TooSoon => "too_soon",
            Self::Busy => "busy",
            Self::NoDestination => "no_destination",
        }
    }
}

/// "Back up now": hand a manual run to the backup job (it runs it; nothing
/// runs in the request). Audited as `backup.run` when asked.
pub async fn request_run(
    parts: &BackupParts<'_>,
    limiter: &RateLimiter,
    actor: &User,
) -> anyhow::Result<RunRequest> {
    if super::usable(parts).is_empty() {
        return Ok(RunRequest::NoDestination);
    }
    let read = &parts.db.read;
    if repo::backups::running_run(read).await?.is_some()
        || repo::cleanup::running(read).await?.is_some()
    {
        return Ok(RunRequest::Busy);
    }
    if limiter
        .once_per(RUN_KEY, RUN_EVERY, Instant::now())
        .is_err()
    {
        return Ok(RunRequest::TooSoon);
    }
    repo::audit::insert(
        &parts.db.write,
        Some(actor.id),
        "backup.run",
        Some("settings:backup"),
        &json!({}),
    )
    .await?;
    parts.manual.store(true, Ordering::Release);
    parts.wake.notify_one();
    Ok(RunRequest::Started)
}

/// The run in progress, for the poller.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Progress {
    /// A run is going, or one was asked for and not started yet.
    pub running: bool,
    pub bytes_sent: u64,
    /// When the run started (stored timestamp); `None` before it starts.
    pub started_at: Option<String>,
}

pub async fn progress(parts: &BackupParts<'_>) -> anyhow::Result<Progress> {
    let run = repo::backups::running_run(&parts.db.read).await?;
    let asked = parts.manual.load(Ordering::Acquire);
    Ok(match run {
        Some(run) => Progress {
            running: true,
            bytes_sent: parts.progress.load(Ordering::Relaxed),
            started_at: Some(run.started_at),
        },
        None => Progress {
            running: asked,
            bytes_sent: 0,
            started_at: None,
        },
    })
}
