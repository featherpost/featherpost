//! What the admin does by hand: connect Google Drive (the consent link,
//! then the callback's code), disconnect it, and ask for a backup now.

use crate::security::permissions::Perm;
use crate::services::access;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::json;

use super::remote::drive::{self, DriveToken};
use super::{
    BackupError, BackupParts, BackupSource, DESTINATION_KEY, Destination, is_loopback_host,
};
use crate::config::DeployMode;
use crate::repo;
use crate::security::rate_limit::RateLimiter;
use crate::security::tokens;
use crate::services::ServiceError;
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
    let pkce = drive::pkce()?;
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

/// The callback's second half (the state already checked), detached from
/// the request: it runs in its own task, so a browser that goes away
/// mid-way cannot leave `drive.json` written without the rest. See
/// [`finish_connect`].
pub async fn connect_detached<S: BackupSource + Send + Sync + 'static>(
    source: S,
    actor: User,
    code: String,
    verifier: String,
    redirect: String,
    now: Timestamp,
) -> Result<(), BackupError> {
    tokio::spawn(async move {
        let parts = source.backup_parts();
        finish_connect(&parts, &actor, &code, &verifier, &redirect, now).await
    })
    .await
    .map_err(super::run::internal)?
}

/// Trade `code` for the refresh token and email, find or create the
/// folder, write `drive.json`, choose Drive when no destination was
/// chosen, and audit `backup.drive_connected` (the email counted, not
/// stored). When the database step fails, `drive.json` is removed again,
/// so the page never shows a connection the error says did not happen.
/// Call it through [`connect_detached`] from a request.
pub async fn finish_connect(
    parts: &BackupParts<'_>,
    actor: &User,
    code: &str,
    verifier: &str,
    redirect: &str,
    now: Timestamp,
) -> Result<(), BackupError> {
    if !access::can(actor, Perm::BackupManage) {
        return Err(BackupError::NotFound);
    }
    let client = parts
        .cfg
        .backup
        .google
        .clone()
        .ok_or(BackupError::NotConfigured)?;
    let ep = parts.drive.clone();
    let secrets_dir = parts.cfg.secrets_dir();
    let (code, verifier, redirect) = (code.to_owned(), verifier.to_owned(), redirect.to_owned());
    let dir = secrets_dir.clone();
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
        drive::save_token(&dir, &token).map_err(|err| {
            tracing::error!(err = %format!("{err:#}"), "cannot save the Drive connection");
            BackupError::Io("cannot save the Drive connection".into())
        })
    })
    .await
    .map_err(super::run::internal)??;

    if let Err(err) = record_connect(parts, actor).await {
        if let Err(undo) = drive::delete_token(&secrets_dir) {
            tracing::error!(err = %format!("{undo:#}"), "cannot remove the Drive connection");
        }
        return Err(super::run::internal(format!("{err:#}")));
    }
    if let Err(err) = super::sync_configured_at(parts, now).await {
        tracing::warn!(err = %format!("{err:#}"), "cannot record when backups were set up");
    }
    parts.wake.notify_one();
    Ok(())
}

/// The database half of a connect: Drive as the default destination and
/// the audit entry, in one transaction.
async fn record_connect(parts: &BackupParts<'_>, actor: &User) -> anyhow::Result<()> {
    let mut tx = parts.db.write.begin().await?;
    let chosen = repo::settings::get::<String>(&mut *tx, DESTINATION_KEY)
        .await?
        .and_then(|code| Destination::from_code(&code));
    if chosen.is_none() {
        repo::settings::set(&mut *tx, DESTINATION_KEY, Destination::Drive.code()).await?;
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "backup.drive_connected",
        Some("settings:backup"),
        &json!({ "email_count": 1 }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// [`disconnect`] in its own task, so a browser that goes away mid-way
/// cannot leave the file deleted without the audit entry.
pub async fn disconnect_detached<S: BackupSource + Send + Sync + 'static>(
    source: S,
    actor: User,
) -> Result<(), ServiceError> {
    tokio::spawn(async move { disconnect(&source.backup_parts(), &actor).await })
        .await
        .map_err(anyhow::Error::from)?
}

/// Ask Google to forget the refresh token (a failure is ignored), delete
/// `drive.json` and audit `backup.drive_disconnected`. Backups already on
/// Drive stay there.
pub async fn disconnect(parts: &BackupParts<'_>, actor: &User) -> Result<(), ServiceError> {
    access::require(actor, Perm::BackupManage)?;
    let ep = parts.drive.clone();
    let secrets_dir = parts.cfg.secrets_dir();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        // An unreadable file is still removed.
        if let Ok(Some(token)) = drive::load_token(&secrets_dir) {
            drive::revoke(&ep, &String::from_utf8_lossy(token.refresh_token.expose()));
        }
        drive::delete_token(&secrets_dir)
    })
    .await
    .map_err(anyhow::Error::from)??;
    repo::audit::insert(
        &parts.db.write,
        Some(actor.id),
        "backup.drive_disconnected",
        Some("settings:backup"),
        &json!({}),
    )
    .await?;
    if let Err(err) = super::sync_configured_at(parts, Timestamp::now()).await {
        tracing::warn!(err = %format!("{err:#}"), "cannot record when backups were set up");
    }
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
) -> Result<RunRequest, ServiceError> {
    access::require(actor, Perm::BackupManage)?;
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
    /// The running run's kind (`scheduled`, `manual`, `export`...); `None`
    /// when no run has started.
    pub kind: Option<String>,
}

pub async fn progress(parts: &BackupParts<'_>) -> anyhow::Result<Progress> {
    let run = repo::backups::running_run(&parts.db.read).await?;
    let asked = parts.manual.load(Ordering::Acquire);
    Ok(match run {
        Some(run) => Progress {
            running: true,
            bytes_sent: parts.progress.load(Ordering::Relaxed),
            started_at: Some(run.started_at),
            kind: Some(run.kind),
        },
        None => Progress {
            running: asked,
            bytes_sent: 0,
            started_at: None,
            kind: None,
        },
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::services::backup::remote::stub::{Reply, stub_replies};
    use crate::services::backup::tests::{GOOGLE_VARS, app_state, user};

    fn json(body: serde_json::Value) -> Reply {
        Reply::new(200, body.to_string()).header("content-type", "application/json")
    }

    async fn audit_count(db: &crate::db::Db, action: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = ?")
            .bind(action)
            .fetch_one(&db.read)
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn connect_finishes_when_the_request_is_dropped() {
        use base64::Engine;
        let (_dir, mut state) = app_state(GOOGLE_VARS).await;
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"email":"owner@gmail.com"}"#);
        let (root, _) = stub_replies(vec![
            json(serde_json::json!({"access_token": "a", "expires_in": 3599,
                "refresh_token": "1//r", "id_token": format!("h.{payload}.s")})),
            json(serde_json::json!({"access_token": "b", "expires_in": 3599})),
            json(serde_json::json!({"files": [{"id": "folder-1"}]})),
        ]);
        state.drive_endpoints = Arc::new(drive::DriveEndpoints {
            auth: format!("{root}auth"),
            token: format!("{root}token"),
            api: format!("{root}drive/v3"),
            upload: format!("{root}upload/drive/v3"),
            revoke: format!("{root}revoke"),
        });
        let actor = user(&state).await;
        let call = connect_detached(
            state.clone(),
            actor,
            "4/code".into(),
            "verifier".into(),
            "http://localhost/cb".into(),
            Timestamp::now(),
        );
        // The request goes away at once: its future is dropped.
        assert!(tokio::time::timeout(Duration::ZERO, call).await.is_err());
        for _ in 0..200 {
            if audit_count(&state.db, "backup.drive_connected").await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(audit_count(&state.db, "backup.drive_connected").await, 1);
        let token = drive::load_token(&state.cfg.secrets_dir())
            .unwrap()
            .unwrap();
        assert_eq!(token.folder_id, "folder-1");
        let chosen = super::super::settings(&state.db).await.unwrap().destination;
        assert_eq!(chosen, Some(Destination::Drive));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn disconnect_finishes_when_the_request_is_dropped() {
        let (_dir, mut state) = app_state(GOOGLE_VARS).await;
        let (root, _) = stub_replies(vec![Reply::new(200, "")]);
        state.drive_endpoints = Arc::new(drive::DriveEndpoints {
            revoke: format!("{root}revoke"),
            ..drive::DriveEndpoints::google()
        });
        crate::services::backup::tests::connect_drive(&state);
        let actor = user(&state).await;
        let call = disconnect_detached(state.clone(), actor);
        assert!(tokio::time::timeout(Duration::ZERO, call).await.is_err());
        for _ in 0..200 {
            if audit_count(&state.db, "backup.drive_disconnected").await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(audit_count(&state.db, "backup.drive_disconnected").await, 1);
        assert!(
            drive::load_token(&state.cfg.secrets_dir())
                .unwrap()
                .is_none()
        );
    }
}
