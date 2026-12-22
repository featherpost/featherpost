//! What the admin does by hand: connect Google Drive (the consent link,
//! then the callback's code; or from the terminal, by pasting the address
//! the browser landed on), disconnect it, and ask for a backup now.

use crate::security::permissions::Perm;
use crate::services::access;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::json;

use super::{BackupError, BackupParts, BackupSource, DESTINATION_KEY, Destination};
use crate::config::Config;
use crate::repo;
use crate::security::rate_limit::RateLimiter;
use crate::security::tokens;
use crate::services::ServiceError;
use crate::services::remote::drive_connect::{self, DriveEndpoints, DriveToken};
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
    crate::services::google::redirect_uri(parts.cfg, host, CALLBACK_PATH)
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
        .google
        .as_ref()
        .ok_or(BackupError::NotConfigured)?;
    let pkce = drive_connect::pkce()?;
    let state = tokens::random_hex();
    let url = drive_connect::authorize_url(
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
    .map_err(super::work::internal)?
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
    let client = parts.cfg.google.clone().ok_or(BackupError::NotConfigured)?;
    let ep = parts.drive.clone();
    let secrets_dir = parts.cfg.secrets_dir();
    let (code, verifier, redirect) = (code.to_owned(), verifier.to_owned(), redirect.to_owned());
    let dir = secrets_dir.clone();
    // Blocking calls to Google, then the file: off the async workers.
    tokio::task::spawn_blocking(move || -> Result<(), BackupError> {
        let (refresh, email) =
            drive_connect::exchange_code(&ep, &client, &code, &verifier, &redirect)?;
        let refresh_text = String::from_utf8_lossy(refresh.expose()).into_owned();
        let access = drive_connect::access_token(&ep, &client, &refresh_text)?;
        let folder_id = drive_connect::find_or_create_folder(&ep, &access)?;
        let token = DriveToken {
            refresh_token: refresh,
            email,
            folder_id,
            connected_at: crate::db::timestamp(now),
        };
        drive_connect::save_token(&dir, &token).map_err(|err| {
            tracing::error!(err = %format!("{err:#}"), "cannot save the Drive connection");
            BackupError::Io("cannot save the Drive connection".into())
        })
    })
    .await
    .map_err(super::work::internal)??;

    if let Err(err) = record_connect(parts, actor).await {
        if let Err(undo) = drive_connect::delete_token(&secrets_dir) {
            tracing::error!(err = %format!("{undo:#}"), "cannot remove the Drive connection");
        }
        return Err(super::work::internal(format!("{err:#}")));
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
        if let Ok(Some(token)) = drive_connect::load_token(&secrets_dir) {
            drive_connect::revoke(&ep, &String::from_utf8_lossy(token.refresh_token.expose()));
        }
        drive_connect::delete_token(&secrets_dir)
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

/// The redirect of the terminal Drive connection. Google sends the browser
/// there; the page does not load and the owner pastes its address back.
pub const PASTE_REDIRECT: &str = "http://localhost";

/// Connect Google Drive from the terminal (spec "Drive on a new machine"):
/// print the consent address with `redirect_uri=http://localhost`, read
/// back the address the browser landed on, trade its code, find the backup
/// folder and save `secrets/drive.json`. The code is never printed or
/// logged.
pub fn drive_paste_flow(
    cfg: &Config,
    ep: &DriveEndpoints,
    read_line: &mut dyn FnMut() -> io::Result<String>,
    print: &mut dyn FnMut(&str),
) -> Result<DriveToken, BackupError> {
    let client = cfg.google.as_ref().ok_or(BackupError::NotConfigured)?;
    let pkce = drive_connect::pkce()?;
    let state = super::restore_fetch::random_hex()?;
    let url = drive_connect::authorize_url(
        ep,
        &client.client_id,
        PASTE_REDIRECT,
        &state,
        &pkce.challenge,
    );
    print("To connect Google Drive, open this address in a browser and allow access:");
    print(&url);
    print(
        "The browser then lands on a page that does not load. Copy that page's address from the address bar and paste it here:",
    );
    let line = read_line()?;
    let code = code_from(&line, &state)?;
    let (refresh, email) =
        drive_connect::exchange_code(ep, client, &code, &pkce.verifier, PASTE_REDIRECT)?;
    let access =
        drive_connect::access_token(ep, client, &String::from_utf8_lossy(refresh.expose()))?;
    let folder_id = drive_connect::find_or_create_folder(ep, &access)?;
    let token = DriveToken {
        refresh_token: refresh,
        email,
        folder_id,
        connected_at: crate::db::timestamp(Timestamp::now()),
    };
    drive_connect::save_token(&cfg.secrets_dir(), &token)
        .map_err(|err| BackupError::Io(format!("{err:#}")))?;
    print(&format!("Google Drive connected ({}).", token.email));
    Ok(token)
}

/// The `code` of the pasted address, once its `state` matches.
fn code_from(line: &str, state: &str) -> Result<String, BackupError> {
    let url = url::Url::parse(line.trim()).map_err(|_| {
        BackupError::Io(
            "paste the whole address the browser shows (it starts with http://localhost)".into(),
        )
    })?;
    let pairs: HashMap<String, String> = url.query_pairs().into_owned().collect();
    if pairs.get("state").map(String::as_str) != Some(state) {
        return Err(BackupError::Io(
            "the pasted address does not belong to this sign-in (state mismatch); run the command again".into(),
        ));
    }
    if let Some(error) = pairs.get("error") {
        return Err(BackupError::Io(format!(
            "Google did not grant access: {error}"
        )));
    }
    pairs
        .get("code")
        .filter(|code| !code.is_empty())
        .cloned()
        .ok_or_else(|| {
            BackupError::Io("the pasted address has no code; paste the whole address".into())
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::services::backup::test_support::{GOOGLE_VARS, app_state, user};
    use crate::services::remote::stub::{Reply, stub_replies};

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
        state.drive_endpoints = Arc::new(drive_connect::DriveEndpoints {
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
        // The request goes away at once: its future is dropped. On a busy
        // multi-thread runtime the spawned work may already be done by then,
        // so the timeout's result is not asserted.
        let _ = tokio::time::timeout(Duration::ZERO, call).await;
        for _ in 0..200 {
            if audit_count(&state.db, "backup.drive_connected").await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(audit_count(&state.db, "backup.drive_connected").await, 1);
        let token = drive_connect::load_token(&state.cfg.secrets_dir())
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
        state.drive_endpoints = Arc::new(drive_connect::DriveEndpoints {
            revoke: format!("{root}revoke"),
            ..drive_connect::DriveEndpoints::google()
        });
        crate::services::backup::test_support::connect_drive(&state);
        let actor = user(&state).await;
        let call = disconnect_detached(state.clone(), actor);
        // The request goes away at once: its future is dropped. On a busy
        // multi-thread runtime the spawned work may already be done by then,
        // so the timeout's result is not asserted.
        let _ = tokio::time::timeout(Duration::ZERO, call).await;
        for _ in 0..200 {
            if audit_count(&state.db, "backup.drive_disconnected").await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(audit_count(&state.db, "backup.drive_disconnected").await, 1);
        assert!(
            drive_connect::load_token(&state.cfg.secrets_dir())
                .unwrap()
                .is_none()
        );
    }

    mod paste {
        use std::cell::RefCell;
        use std::path::Path;
        use std::rc::Rc;

        use base64::Engine as _;

        use super::*;
        use crate::services::remote::drive_connect::load_token;
        use crate::services::remote::stub::{Reply, stub_replies};

        fn google_cfg(dir: &Path) -> Config {
            let data = dir.to_string_lossy().into_owned();
            Config::from_lookup(|key| match key {
                "DATA_DIR" => Some(data.clone()),
                "GOOGLE_CLIENT_ID" => Some("cid.apps.googleusercontent.com".into()),
                "GOOGLE_CLIENT_SECRET" => Some("GOCSPX-secret".into()),
                _ => None,
            })
            .unwrap()
        }

        fn endpoints(root: &url::Url) -> DriveEndpoints {
            DriveEndpoints {
                auth: format!("{root}auth"),
                token: format!("{root}token"),
                api: format!("{root}drive/v3"),
                upload: format!("{root}upload/drive/v3"),
                revoke: format!("{root}revoke"),
            }
        }

        fn google_replies() -> Vec<Reply> {
            let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(r#"{"email":"owner@example.com"}"#);
            vec![
                Reply::new(
                    200,
                    serde_json::json!({"access_token": "ya29.a", "expires_in": 3599,
                        "refresh_token": "1//refresh", "id_token": format!("e30.{payload}.c2ln")})
                    .to_string(),
                ),
                Reply::new(200, r#"{"access_token":"ya29.b","expires_in":3599}"#),
                Reply::new(200, r#"{"files":[{"id":"FOLDER1"}]}"#),
            ]
        }

        /// Runs the flow; `answer` turns the printed authorize URL's state
        /// into the pasted line.
        fn flow(
            cfg: &Config,
            ep: &DriveEndpoints,
            answer: impl Fn(&str) -> String,
        ) -> (Result<DriveToken, BackupError>, Vec<String>) {
            let printed = Rc::new(RefCell::new(Vec::<String>::new()));
            let out = printed.clone();
            let mut print = move |line: &str| out.borrow_mut().push(line.to_string());
            let seen = printed.clone();
            let mut read_line = move || {
                let lines = seen.borrow();
                let url = lines
                    .iter()
                    .find_map(|l| url::Url::parse(l.trim()).ok())
                    .expect("an authorize URL was printed");
                let state = url
                    .query_pairs()
                    .find(|(k, _)| k == "state")
                    .map(|(_, v)| v.into_owned())
                    .unwrap();
                let redirect = url
                    .query_pairs()
                    .find(|(k, _)| k == "redirect_uri")
                    .map(|(_, v)| v.into_owned())
                    .unwrap();
                assert_eq!(redirect, "http://localhost");
                Ok(answer(&state))
            };
            let result = drive_paste_flow(cfg, ep, &mut read_line, &mut print);
            let lines = printed.borrow().clone();
            (result, lines)
        }

        #[test]
        fn paste_flow_extracts_code() {
            let dir = tempfile::tempdir().unwrap();
            let cfg = google_cfg(dir.path());
            let (root, seen) = stub_replies(google_replies());
            let (result, printed) = flow(&cfg, &endpoints(&root), |state| {
                format!("  http://localhost/?state={state}&code=4/abc&scope=email\n")
            });
            let token = result.unwrap();
            assert_eq!(token.email, "owner@example.com");
            assert_eq!(token.folder_id, "FOLDER1");
            let saved = load_token(&cfg.secrets_dir()).unwrap().unwrap();
            assert_eq!(saved.refresh_token.expose(), b"1//refresh");
            let seen = seen.lock().unwrap();
            let form: Vec<(String, String)> = url::form_urlencoded::parse(&seen[0].body)
                .into_owned()
                .collect();
            let get = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
            assert_eq!(get("code"), Some("4/abc"));
            assert_eq!(get("redirect_uri"), Some("http://localhost"));
            assert!(get("code_verifier").is_some());
            // The code is never shown back.
            assert!(printed.iter().all(|l| !l.contains("4/abc")), "{printed:?}");
        }

        #[test]
        fn paste_flow_refuses_a_state_mismatch() {
            let dir = tempfile::tempdir().unwrap();
            let cfg = google_cfg(dir.path());
            let (root, seen) = stub_replies(Vec::new());
            let (result, _) = flow(&cfg, &endpoints(&root), |_| {
                "http://localhost/?state=forged&code=4/abc".into()
            });
            let err = result.unwrap_err();
            assert!(err.to_string().contains("state"), "{err}");
            assert!(!err.to_string().contains("4/abc"));
            assert!(seen.lock().unwrap().is_empty());
            assert!(load_token(&cfg.secrets_dir()).unwrap().is_none());

            // No code (the owner refused): a clear error, nothing called.
            let (result, _) = flow(&cfg, &endpoints(&root), |state| {
                format!("http://localhost/?state={state}&error=access_denied")
            });
            assert!(result.unwrap_err().to_string().contains("access_denied"));
            assert!(seen.lock().unwrap().is_empty());
        }

        #[test]
        fn paste_flow_needs_the_google_client() {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().to_string_lossy().into_owned();
            let cfg = Config::from_lookup(|k| (k == "DATA_DIR").then(|| data.clone())).unwrap();
            let ep = DriveEndpoints::google();
            let err =
                drive_paste_flow(&cfg, &ep, &mut || Ok(String::new()), &mut |_| {}).unwrap_err();
            assert_eq!(err.code(), "not_configured");
        }
    }
}
