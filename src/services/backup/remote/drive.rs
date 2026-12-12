//! Google Drive destination: the OAuth connect (PKCE, code exchange,
//! revoke), `drive.json`, and the client over the Drive v3 REST API.
//!
//! Every backup file lives flat in one folder the app created
//! ("Featherpost backup"), named with `/` replaced by `__`. Uploads are
//! resumable, in 8 MiB chunks from one reused buffer. The access token is
//! kept in memory only and refreshed on expiry or on a `401`.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Context;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::super::crypt::HashWriter;
use super::{BackupError, Remote, RemoteEntry, retry_with, with_retry};
use crate::config::{GoogleClient, Secret};

/// The OAuth scope: only files the app created, plus the account email.
pub const SCOPE: &str = "https://www.googleapis.com/auth/drive.file openid email";
/// The Drive folder every backup file goes into.
pub const FOLDER_NAME: &str = "Featherpost backup";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
/// One upload chunk (a multiple of the 256 KiB Drive requires).
pub const CHUNK: usize = 8 * 1024 * 1024;
const TOKEN_FILE: &str = "drive.json";
/// Longest error or JSON answer read into memory.
const ERROR_BODY_MAX: u64 = 64 * 1024;
const JSON_BODY_MAX: u64 = 16 * 1024 * 1024;
const BUF: usize = 64 * 1024;
/// An access token is renewed this long before Google says it expires.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// The parts of an answer the client uses.
struct Reply {
    status: u16,
    location: Option<String>,
    range: Option<String>,
    body: ureq::Body,
}

/// Run a ureq call (`?` on a transport error) into a [`Reply`].
macro_rules! reply {
    ($call:expr) => {{
        let response = $call.map_err(transport)?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let (location, range) = (header("location"), header("range"));
        Reply {
            status: response.status().as_u16(),
            location,
            range,
            body: response.into_body(),
        }
    }};
}

/// The Google endpoints (injectable for tests).
#[derive(Debug, Clone)]
pub struct DriveEndpoints {
    pub auth: String,
    pub token: String,
    pub api: String,
    pub upload: String,
    pub revoke: String,
}

impl DriveEndpoints {
    pub fn google() -> Self {
        Self {
            auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            api: "https://www.googleapis.com/drive/v3".into(),
            upload: "https://www.googleapis.com/upload/drive/v3".into(),
            revoke: "https://oauth2.googleapis.com/revoke".into(),
        }
    }
}

/// What `drive.json` holds. `Debug` hides the refresh token.
#[derive(Clone)]
pub struct DriveToken {
    pub refresh_token: Secret,
    pub email: String,
    pub folder_id: String,
    pub connected_at: String,
}

impl std::fmt::Debug for DriveToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DriveToken")
            .field("refresh_token", &"**redacted**")
            .field("email", &self.email)
            .field("folder_id", &self.folder_id)
            .field("connected_at", &self.connected_at)
            .finish()
    }
}

/// The JSON form of [`DriveToken`].
#[derive(Serialize, Deserialize)]
struct TokenFile {
    refresh_token: String,
    email: String,
    folder_id: String,
    connected_at: String,
}

/// The saved Drive connection, or `None` when Drive is not connected.
pub fn load_token(secrets_dir: &Path) -> anyhow::Result<Option<DriveToken>> {
    let path = secrets_dir.join(TOKEN_FILE);
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other.with_context(|| format!("reading {}", path.display()))?,
    };
    // serde's message can quote a value; only its position is reported.
    let file: TokenFile = serde_json::from_str(&text).map_err(|e| {
        anyhow::anyhow!(
            "{} is not a valid Drive token file (line {}, column {})",
            path.display(),
            e.line(),
            e.column()
        )
    })?;
    Ok(Some(DriveToken {
        refresh_token: Secret::new(file.refresh_token),
        email: file.email,
        folder_id: file.folder_id,
        connected_at: file.connected_at,
    }))
}

/// Write `drive.json` (mode 0600) in `secrets_dir` (mode 0700), through a
/// temporary file and a rename.
pub fn save_token(secrets_dir: &Path, t: &DriveToken) -> anyhow::Result<()> {
    std::fs::create_dir_all(secrets_dir)
        .with_context(|| format!("creating {}", secrets_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(secrets_dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting {}", secrets_dir.display()))?;
    }
    let json = serde_json::to_vec_pretty(&TokenFile {
        refresh_token: String::from_utf8_lossy(t.refresh_token.expose()).into_owned(),
        email: t.email.clone(),
        folder_id: t.folder_id.clone(),
        connected_at: t.connected_at.clone(),
    })?;
    let path = secrets_dir.join(TOKEN_FILE);
    let tmp = secrets_dir.join(format!("{TOKEN_FILE}.tmp"));
    // A leftover could have looser permissions; the mode applies on create.
    let _ = std::fs::remove_file(&tmp);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write = || -> std::io::Result<()> {
        let mut file = options.open(&tmp)?;
        file.write_all(&json)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        #[cfg(unix)]
        File::open(secrets_dir)?.sync_all()?;
        Ok(())
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("writing {}", path.display()))
    })
}

/// Remove `drive.json`; already gone is fine.
pub fn delete_token(secrets_dir: &Path) -> anyhow::Result<()> {
    let path = secrets_dir.join(TOKEN_FILE);
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(anyhow::Error::new(e).context(format!("removing {}", path.display())))
        }
        _ => Ok(()),
    }
}

/// A PKCE pair (RFC 7636, S256).
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

/// A fresh PKCE pair: a 64-character random verifier. `Io` when the OS
/// random number generator fails.
pub fn pkce() -> Result<Pkce, BackupError> {
    let mut bytes = [0_u8; 48];
    getrandom::fill(&mut bytes).map_err(|e| BackupError::Io(e.to_string()))?;
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = challenge_of(&verifier);
    Ok(Pkce {
        verifier,
        challenge,
    })
}

/// base64url(SHA-256(verifier)), unpadded.
fn challenge_of(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Google's consent page for the Drive connection.
pub fn authorize_url(
    ep: &DriveEndpoints,
    client_id: &str,
    redirect: &str,
    state: &str,
    challenge: &str,
) -> String {
    let mut url = url::Url::parse(&ep.auth).expect("the Google authorize endpoint is a URL");
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect)
        .append_pair("response_type", "code")
        .append_pair("scope", SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state);
    url.into()
}

/// Trade the callback's `code` for the refresh token and the account email
/// (read from the ID token, which came straight from Google over TLS and is
/// only a label, so its signature is not checked).
pub fn exchange_code(
    ep: &DriveEndpoints,
    client: &GoogleClient,
    code: &str,
    verifier: &str,
    redirect: &str,
) -> Result<(Secret, String), BackupError> {
    let secret = String::from_utf8_lossy(client.client_secret.expose());
    let reply = token_call(
        &super::agent(),
        ep,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("client_id", &client.client_id),
            ("client_secret", &secret),
            ("redirect_uri", redirect),
        ],
        &[&secret, code, verifier],
    )?;
    let refresh = reply
        .refresh_token
        .filter(|t| !t.is_empty())
        .ok_or_else(|| BackupError::Remote("Google sent no refresh token".into()))?;
    let email = reply
        .id_token
        .as_deref()
        .and_then(email_of)
        .ok_or_else(|| BackupError::Remote("Google sent no account email".into()))?;
    Ok((Secret::new(refresh), email))
}

/// A fresh access token for `refresh` (for the connect callback, which
/// needs one to find the folder before `drive.json` exists).
pub fn access_token(
    ep: &DriveEndpoints,
    client: &GoogleClient,
    refresh: &str,
) -> Result<String, BackupError> {
    refresh_access(&super::agent(), ep, client, refresh).map(|a| a.token)
}

/// The id of the "Featherpost backup" folder, created when missing.
pub fn find_or_create_folder(ep: &DriveEndpoints, access: &str) -> Result<String, BackupError> {
    let agent = super::agent();
    let bearer = format!("Bearer {access}");
    let secrets = [access];
    let q = format!(
        "name='{}' and mimeType='{FOLDER_MIME}' and trashed=false",
        escape_q(FOLDER_NAME)
    );
    let url = endpoint(
        &ep.api,
        &["files"],
        &[("q", &q), ("fields", "files(id)"), ("spaces", "drive")],
    )?;
    let found: FileList = with_retry(|| {
        let reply = reply!(agent.get(&url).header("Authorization", &bearer).call());
        read_json(check(reply, &secrets)?, "Google Drive")
    })?;
    if let Some(folder) = found.files.into_iter().next() {
        return Ok(folder.id);
    }
    // Not retried: a lost answer would leave a second folder.
    let url = endpoint(&ep.api, &["files"], &[("fields", "id")])?;
    let meta = serde_json::json!({"name": FOLDER_NAME, "mimeType": FOLDER_MIME}).to_string();
    let reply = reply!(
        agent
            .post(&url)
            .header("Authorization", &bearer)
            .content_type("application/json; charset=UTF-8")
            .send(meta.as_bytes())
    );
    let created: FileItem = read_json(check(reply, &secrets)?, "Google Drive")?;
    Ok(created.id)
}

/// Ask Google to forget `refresh`. A failure is only logged.
pub fn revoke(ep: &DriveEndpoints, refresh: &str) {
    match super::agent()
        .post(&ep.revoke)
        .send_form([("token", refresh)])
    {
        Ok(response) if response.status().is_success() => {}
        Ok(response) => {
            tracing::warn!(
                status = response.status().as_u16(),
                "Google did not revoke the Drive token"
            )
        }
        Err(err) => tracing::warn!(error = %err, "Google Drive token revoke failed"),
    }
}

fn transport(err: ureq::Error) -> BackupError {
    super::transport("Google Drive", err)
}

/// The body of a 2xx answer, or the error it maps to; `secrets` are
/// removed from any text kept.
fn check(reply: Reply, secrets: &[&str]) -> Result<ureq::Body, BackupError> {
    let status = reply.status;
    if (200..300).contains(&status) {
        return Ok(reply.body);
    }
    if status == 429 || status >= 500 {
        tracing::warn!(status, "Google Drive is busy or failing");
        return Err(BackupError::Network);
    }
    let mut body = reply.body;
    let text = body
        .with_config()
        .limit(ERROR_BODY_MAX)
        .lossy_utf8(true)
        .read_to_string()
        .unwrap_or_default();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let error = &json["error"];
    // The OAuth endpoints: {"error": "invalid_grant", "error_description": …}.
    if let Some(code) = error.as_str() {
        if code == "invalid_grant" {
            return Err(BackupError::DriveUnauthorized);
        }
        let message = json["error_description"].as_str().unwrap_or_default();
        return Err(BackupError::remote(
            &format!("Google {status} {code}: {message}"),
            secrets,
        ));
    }
    // The Drive API: {"error": {"errors": [{"reason": …}], "message": …}}.
    if status == 401 {
        return Err(BackupError::DriveUnauthorized);
    }
    let reasons: Vec<&str> = ["errors", "details"]
        .iter()
        .filter_map(|list| error[*list].as_array())
        .flatten()
        .filter_map(|e| e["reason"].as_str())
        .collect();
    if status == 403 {
        if reasons
            .iter()
            .any(|r| matches!(*r, "storageQuotaExceeded" | "quotaExceeded"))
        {
            return Err(BackupError::DriveQuota);
        }
        if reasons
            .iter()
            .any(|r| matches!(*r, "rateLimitExceeded" | "userRateLimitExceeded"))
        {
            tracing::warn!(status, "Google Drive rate limit");
            return Err(BackupError::Network);
        }
    }
    let message = error["message"].as_str().unwrap_or_default();
    let reason = reasons.first().copied().unwrap_or_default();
    Err(BackupError::remote(
        &format!("Google Drive {status} {reason}: {message}"),
        secrets,
    ))
}

/// A JSON answer, read whole (bounded). serde's message can quote a value,
/// so it is not kept.
fn read_json<T: DeserializeOwned>(body: ureq::Body, who: &str) -> Result<T, BackupError> {
    let mut body = body;
    let text = body
        .with_config()
        .limit(JSON_BODY_MAX)
        .read_to_string()
        .map_err(transport)?;
    serde_json::from_str(&text)
        .map_err(|_| BackupError::Remote(format!("{who} sent an answer that could not be read")))
}

/// `base` with `segments` appended (each encoded) and `query`.
fn endpoint(base: &str, segments: &[&str], query: &[(&str, &str)]) -> Result<String, BackupError> {
    let mut url = url::Url::parse(base)
        .map_err(|_| BackupError::Remote("bad Google Drive endpoint".into()))?;
    url.path_segments_mut()
        .map_err(|_| BackupError::Remote("bad Google Drive endpoint".into()))?
        .pop_if_empty()
        .extend(segments);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    Ok(url.into())
}

/// A value inside single quotes in a Drive `q`.
fn escape_q(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

/// The Drive name of a remote name: flat, `/` → `__`.
fn flatten(name: &str) -> String {
    name.replace('/', "__")
}

fn unflatten(name: &str) -> String {
    name.replace("__", "/")
}

/// The `email` claim of a JWT, unverified.
fn email_of(jwt: &str) -> Option<String> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims["email"]
        .as_str()
        .filter(|e| !e.is_empty())
        .map(str::to_owned)
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    id_token: Option<String>,
}

fn token_call(
    agent: &ureq::Agent,
    ep: &DriveEndpoints,
    form: &[(&str, &str)],
    secrets: &[&str],
) -> Result<TokenReply, BackupError> {
    let reply = reply!(agent.post(&ep.token).send_form(form.iter().copied()));
    read_json(check(reply, secrets)?, "Google")
}

/// An access token and when to renew it.
struct Access {
    token: String,
    until: Instant,
}

fn refresh_access(
    agent: &ureq::Agent,
    ep: &DriveEndpoints,
    client: &GoogleClient,
    refresh: &str,
) -> Result<Access, BackupError> {
    let secret = String::from_utf8_lossy(client.client_secret.expose());
    let reply = token_call(
        agent,
        ep,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", &client.client_id),
            ("client_secret", &secret),
        ],
        &[&secret, refresh],
    )?;
    let lifetime = Duration::from_secs(reply.expires_in.unwrap_or(3600));
    Ok(Access {
        token: reply.access_token,
        until: Instant::now() + lifetime.saturating_sub(EXPIRY_MARGIN),
    })
}

#[derive(Deserialize)]
struct FileList {
    #[serde(default)]
    files: Vec<FileItem>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct FileItem {
    id: String,
    #[serde(default)]
    name: String,
    /// Drive sends sizes as strings.
    size: Option<String>,
}

/// Where a resumable upload stands.
enum Step {
    /// Bytes before this offset are stored.
    At(u64),
    /// Finished: the file id and the size Drive stored.
    Done(FileItem),
}

/// The Google Drive client. Holds the client secret and the tokens; it has
/// no `Debug`.
pub struct Drive {
    agent: ureq::Agent,
    ep: DriveEndpoints,
    client: GoogleClient,
    token: DriveToken,
    access: Mutex<Option<Access>>,
    /// The wait between retries ([`std::thread::sleep`]; instant in tests).
    sleep: fn(Duration),
}

impl Drive {
    pub fn new(ep: DriveEndpoints, client: GoogleClient, token: DriveToken) -> Self {
        Self {
            agent: super::agent(),
            ep,
            client,
            token,
            access: Mutex::new(None),
            sleep: std::thread::sleep,
        }
    }

    /// A valid access token, refreshed when it is near its expiry.
    fn access(&self) -> Result<String, BackupError> {
        let mut access = self.access.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = access.as_ref().filter(|a| Instant::now() < a.until) {
            return Ok(a.token.clone());
        }
        let refresh = String::from_utf8_lossy(self.token.refresh_token.expose());
        let fresh = refresh_access(&self.agent, &self.ep, &self.client, &refresh)?;
        let token = fresh.token.clone();
        *access = Some(fresh);
        Ok(token)
    }

    /// Send a request with the access token; on a `401` refresh it once
    /// and send again (a second `401` maps to `drive_unauthorized`).
    fn authed(
        &self,
        mut send: impl FnMut(&str) -> Result<Reply, BackupError>,
    ) -> Result<Reply, BackupError> {
        let reply = send(&format!("Bearer {}", self.access()?))?;
        if reply.status != 401 {
            return Ok(reply);
        }
        *self.access.lock().unwrap_or_else(|e| e.into_inner()) = None;
        send(&format!("Bearer {}", self.access()?))
    }

    fn check(&self, reply: Reply) -> Result<ureq::Body, BackupError> {
        let secret = String::from_utf8_lossy(self.client.client_secret.expose());
        let refresh = String::from_utf8_lossy(self.token.refresh_token.expose());
        let access = self
            .access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|a| a.token.clone())
            .unwrap_or_default();
        check(reply, &[&secret, &refresh, &access])
    }

    /// `files.list` in the backup folder: one page.
    fn list_page(
        &self,
        q: &str,
        fields: &str,
        page: Option<&str>,
    ) -> Result<FileList, BackupError> {
        let mut query = vec![("q", q), ("pageSize", "1000"), ("fields", fields)];
        if let Some(page) = page {
            query.push(("pageToken", page));
        }
        let url = endpoint(&self.ep.api, &["files"], &query)?;
        let reply = self.authed(|bearer| {
            Ok(reply!(
                self.agent.get(&url).header("Authorization", bearer).call()
            ))
        })?;
        read_json(self.check(reply)?, "Google Drive")
    }

    /// The id of the file `name` in the folder, if there is one.
    fn find_id(&self, name: &str) -> Result<Option<String>, BackupError> {
        let q = format!(
            "name = '{}' and '{}' in parents and trashed = false",
            escape_q(&flatten(name)),
            escape_q(&self.token.folder_id)
        );
        let list = retry_with(&self.sleep, || self.list_page(&q, "files(id)", None))?;
        Ok(list.files.into_iter().next().map(|f| f.id))
    }

    /// Open a resumable upload session; returns its URL.
    fn start_upload(&self, flat: &str, size: u64) -> Result<String, BackupError> {
        let url = endpoint(
            &self.ep.upload,
            &["files"],
            &[("uploadType", "resumable"), ("fields", "id,size")],
        )?;
        let meta = serde_json::json!({"name": flat, "parents": [self.token.folder_id]}).to_string();
        let reply = self.authed(|bearer| {
            Ok(reply!(
                self.agent
                    .post(&url)
                    .header("Authorization", bearer)
                    .header("X-Upload-Content-Type", "application/octet-stream")
                    .header("X-Upload-Content-Length", size.to_string())
                    .content_type("application/json; charset=UTF-8")
                    .send(meta.as_bytes())
            ))
        })?;
        let location = reply.location.clone();
        self.check(reply)?;
        let location = location
            .ok_or_else(|| BackupError::Remote("Google Drive gave no upload session".into()))?;
        // Google answers with an absolute URL; a relative one is resolved.
        url::Url::parse(&self.ep.upload)
            .and_then(|base| base.join(&location))
            .map(String::from)
            .map_err(|_| BackupError::Remote("Google Drive gave a bad upload session".into()))
    }

    /// Send the chunk at `offset` from `file` through `buf`.
    fn send_chunk(
        &self,
        session: &str,
        file: &mut File,
        buf: &mut [u8],
        offset: u64,
        size: u64,
    ) -> Result<Step, BackupError> {
        if offset >= size {
            return self.upload_status(session, size);
        }
        let n = usize::try_from(size - offset).map_or(buf.len(), |left| left.min(buf.len()));
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut buf[..n])?;
        let chunk = &buf[..n];
        let range = format!("bytes {offset}-{}/{size}", offset + n as u64 - 1);
        let reply = self.authed(|bearer| {
            Ok(reply!(
                self.agent
                    .put(session)
                    .header("Authorization", bearer)
                    .header("Content-Range", &range)
                    .send(chunk)
            ))
        })?;
        self.upload_step(reply)
    }

    /// Ask the session how much it has (after a broken chunk).
    fn upload_status(&self, session: &str, size: u64) -> Result<Step, BackupError> {
        let range = format!("bytes */{size}");
        let reply = self.authed(|bearer| {
            Ok(reply!(
                self.agent
                    .put(session)
                    .header("Authorization", bearer)
                    .header("Content-Range", &range)
                    .send(&[][..])
            ))
        })?;
        self.upload_step(reply)
    }

    fn upload_step(&self, reply: Reply) -> Result<Step, BackupError> {
        match reply.status {
            // `Range: bytes=0-<last>`; none means nothing is stored yet.
            308 => match reply.range.as_deref() {
                None => Ok(Step::At(0)),
                Some(range) => range
                    .strip_prefix("bytes=0-")
                    .and_then(|last| last.trim().parse::<u64>().ok())
                    .map(|last| Step::At(last + 1))
                    .ok_or_else(|| {
                        BackupError::Remote(format!("Google Drive sent a bad range: {range}"))
                    }),
            },
            200 | 201 => read_json(reply.body, "Google Drive").map(Step::Done),
            status => {
                self.check(reply)?;
                Err(BackupError::Remote(format!(
                    "Google Drive answered the upload with {status}"
                )))
            }
        }
    }

    /// One download of the file `id`, written to `out`.
    fn get_once(&self, id: &str, out: &mut dyn Write) -> Result<(), BackupError> {
        let url = endpoint(&self.ep.api, &["files", id], &[("alt", "media")])?;
        let reply = self.authed(|bearer| {
            Ok(reply!(
                self.agent.get(&url).header("Authorization", bearer).call()
            ))
        })?;
        if reply.status == 404 {
            return Err(BackupError::PackMissing);
        }
        let mut reader = self.check(reply)?.into_reader();
        let mut buf = vec![0u8; BUF];
        loop {
            let n = reader.read(&mut buf).map_err(|err| {
                tracing::warn!(error = %err, "Google Drive download broke off");
                BackupError::Network
            })?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }
        Ok(())
    }

    /// The file id of `name`: `id` when known, else looked up.
    fn id_of(&self, name: &str, id: Option<&str>) -> Result<String, BackupError> {
        match id {
            Some(id) => Ok(id.to_string()),
            None => self.find_id(name)?.ok_or(BackupError::PackMissing),
        }
    }
}

impl Remote for Drive {
    fn kind(&self) -> &'static str {
        "drive"
    }

    fn place(&self) -> String {
        self.token.folder_id.clone()
    }

    fn put(
        &self,
        name: &str,
        file: &Path,
        size: u64,
        _sha256: &str,
    ) -> Result<Option<String>, BackupError> {
        let mut file = File::open(file)?;
        if file.metadata()?.len() != size {
            return Err(BackupError::Integrity(format!(
                "{name} changed size before upload"
            )));
        }
        let session = retry_with(&self.sleep, || self.start_upload(&flatten(name), size))?;
        // The one upload buffer, reused for every chunk.
        let len = usize::try_from(size).map_or(CHUNK, |s| s.clamp(1, CHUNK));
        let mut buf = vec![0u8; len];
        #[cfg(test)]
        UPLOAD_BUFFERS.set(UPLOAD_BUFFERS.get() + 1);

        let mut offset = 0;
        // After a broken chunk the session is asked what it holds, and the
        // upload goes on from there instead of from the start.
        let mut unsure = false;
        loop {
            let step = retry_with(&self.sleep, || {
                if unsure {
                    match self.upload_status(&session, size)? {
                        Step::At(stored) => offset = stored,
                        done => return Ok(done),
                    }
                    unsure = false;
                }
                let step = self.send_chunk(&session, &mut file, &mut buf, offset, size);
                unsure = matches!(step, Err(BackupError::Network));
                step
            })?;
            match step {
                Step::At(stored) if stored > offset && stored <= size => offset = stored,
                Step::At(stored) => {
                    return Err(BackupError::Remote(format!(
                        "Google Drive stored up to {stored} of {size} bytes after {offset}"
                    )));
                }
                Step::Done(stored) => {
                    if stored.size.is_some_and(|s| s != size.to_string()) {
                        return Err(BackupError::Integrity(format!(
                            "{name} has a different size on Google Drive"
                        )));
                    }
                    return Ok(Some(stored.id));
                }
            }
        }
    }

    fn get(&self, name: &str, id: Option<&str>, to: &Path) -> Result<(), BackupError> {
        let result = self.id_of(name, id).and_then(|id| {
            retry_with(&self.sleep, || {
                let result = File::create(to)
                    .map_err(BackupError::from)
                    .and_then(|mut out| {
                        self.get_once(&id, &mut out)?;
                        Ok(out.sync_all()?)
                    });
                if result.is_err() {
                    let _ = std::fs::remove_file(to);
                }
                result
            })
        });
        if result.is_err() {
            let _ = std::fs::remove_file(to);
        }
        result
    }

    fn get_hashed(&self, name: &str, id: Option<&str>) -> Result<(u64, String), BackupError> {
        let id = self.id_of(name, id)?;
        retry_with(&self.sleep, || {
            let mut sink = HashWriter::sink();
            self.get_once(&id, &mut sink)?;
            Ok(sink.finish())
        })
    }

    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, BackupError> {
        let flat = flatten(prefix);
        let q = format!(
            "'{}' in parents and trashed = false",
            escape_q(&self.token.folder_id)
        );
        let mut all = Vec::new();
        let mut page: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let list = retry_with(&self.sleep, || {
                self.list_page(&q, "nextPageToken,files(id,name,size)", page.as_deref())
            })?;
            for file in list.files {
                if !file.name.starts_with(&flat) {
                    continue;
                }
                let size = file
                    .size
                    .as_deref()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| {
                        BackupError::Remote(format!(
                            "Google Drive listing has no valid size for {}",
                            file.name
                        ))
                    })?;
                all.push(RemoteEntry {
                    name: unflatten(&file.name),
                    size,
                    id: Some(file.id),
                });
            }
            match list.next_page_token {
                Some(next) if !seen.insert(next.clone()) => {
                    return Err(BackupError::Remote(
                        "Google Drive listing repeated a page token".into(),
                    ));
                }
                Some(next) => page = Some(next),
                None => return Ok(all),
            }
        }
    }

    fn delete(&self, name: &str, id: Option<&str>) -> Result<(), BackupError> {
        let id = match id {
            Some(id) => id.to_string(),
            None => match self.find_id(name)? {
                Some(id) => id,
                None => return Ok(()),
            },
        };
        let url = endpoint(&self.ep.api, &["files", &id], &[])?;
        retry_with(&self.sleep, || {
            let reply = self.authed(|bearer| {
                Ok(reply!(
                    self.agent
                        .delete(&url)
                        .header("Authorization", bearer)
                        .call()
                ))
            })?;
            // Already gone.
            if reply.status == 404 {
                return Ok(());
            }
            self.check(reply).map(|_| ())
        })
    }
}

#[cfg(test)]
thread_local! {
    /// Upload buffers allocated on this thread.
    static UPLOAD_BUFFERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use sha2::{Digest, Sha256};

    use super::super::stub::{Recorded, Reply, stub_replies};
    use super::*;

    const CLIENT_SECRET: &str = "GOCSPX-client-secret-1";
    const REFRESH: &str = "1//refresh-token-xyz";
    const ACCESS: &str = "ya29.access-token-abc";
    const MIB: usize = 1024 * 1024;

    fn endpoints(root: &url::Url) -> DriveEndpoints {
        DriveEndpoints {
            auth: format!("{root}auth"),
            token: format!("{root}token"),
            api: format!("{root}drive/v3"),
            upload: format!("{root}upload/drive/v3"),
            revoke: format!("{root}revoke"),
        }
    }

    fn google() -> GoogleClient {
        GoogleClient {
            client_id: "cid.apps.googleusercontent.com".into(),
            client_secret: Secret::new(CLIENT_SECRET),
        }
    }

    fn token() -> DriveToken {
        DriveToken {
            refresh_token: Secret::new(REFRESH),
            email: "owner@example.com".into(),
            folder_id: "FOLDER".into(),
            connected_at: "2026-12-12T00:00:00Z".into(),
        }
    }

    fn drive(root: &url::Url) -> Drive {
        let mut drive = Drive::new(endpoints(root), google(), token());
        drive.sleep = |_| {};
        drive
    }

    #[test]
    fn drive_place_is_the_folder() {
        let root: url::Url = "http://127.0.0.1:1/".parse().unwrap();
        assert_eq!(drive(&root).place(), "FOLDER");
        let mut other = token();
        other.folder_id = "OTHER".into();
        let moved = Drive::new(endpoints(&root), google(), other);
        assert_ne!(moved.place(), drive(&root).place());
    }

    fn access_reply() -> Reply {
        Reply::new(
            200,
            format!(r#"{{"access_token":"{ACCESS}","expires_in":3599,"token_type":"Bearer"}}"#),
        )
    }

    fn json(status: u16, value: serde_json::Value) -> Reply {
        Reply::new(status, value.to_string())
    }

    fn api_error(status: u16, reason: &str, message: &str) -> Reply {
        json(
            status,
            serde_json::json!({"error": {"code": status, "message": message,
                "errors": [{"domain": "usageLimits", "reason": reason, "message": message}]}}),
        )
    }

    /// The query pairs of a recorded request line.
    fn query(req: &Recorded) -> Vec<(String, String)> {
        let target = req.line.split(' ').nth(1).unwrap();
        url::Url::parse(&format!("http://x{target}"))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    fn pair<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
        pairs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn form(req: &Recorded) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&req.body)
            .into_owned()
            .collect()
    }

    #[test]
    fn authorize_url_has_scope_pkce_offline() {
        let ep = endpoints(&url::Url::parse("https://accounts.example/").unwrap());
        let url = authorize_url(
            &ep,
            "cid",
            "https://admin.example/admin/settings/backup/drive/callback",
            "st4te",
            "chal",
        );
        let url = url::Url::parse(&url).unwrap();
        assert_eq!(url.path(), "/auth");
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(pair(&pairs, "client_id"), Some("cid"));
        assert_eq!(
            pair(&pairs, "redirect_uri"),
            Some("https://admin.example/admin/settings/backup/drive/callback")
        );
        assert_eq!(pair(&pairs, "response_type"), Some("code"));
        assert_eq!(
            pair(&pairs, "scope"),
            Some("https://www.googleapis.com/auth/drive.file openid email")
        );
        assert_eq!(pair(&pairs, "access_type"), Some("offline"));
        assert_eq!(pair(&pairs, "prompt"), Some("consent"));
        assert_eq!(pair(&pairs, "code_challenge"), Some("chal"));
        assert_eq!(pair(&pairs, "code_challenge_method"), Some("S256"));
        assert_eq!(pair(&pairs, "state"), Some("st4te"));

        // RFC 7636 appendix B.
        assert_eq!(
            challenge_of("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let a = pkce().unwrap();
        let b = pkce().unwrap();
        assert_ne!(a.verifier, b.verifier);
        assert!((43..=64).contains(&a.verifier.len()), "{}", a.verifier);
        assert!(
            a.verifier
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        assert_eq!(a.challenge, challenge_of(&a.verifier));
    }

    #[test]
    fn exchange_reads_email_from_id_token() {
        let payload = URL_SAFE_NO_PAD.encode(r#"{"iss":"https://accounts.google.com","sub":"1","email":"owner@example.com","email_verified":true}"#);
        let id_token = format!("eyJhbGciOiJSUzI1NiJ9.{payload}.c2ln");
        let (root, seen) = stub_replies(vec![json(
            200,
            serde_json::json!({"access_token": ACCESS, "expires_in": 3599,
                "refresh_token": REFRESH, "id_token": id_token, "token_type": "Bearer"}),
        )]);
        let (refresh, email) = exchange_code(
            &endpoints(&root),
            &google(),
            "4/code",
            "verif",
            "http://localhost/cb",
        )
        .unwrap();
        assert_eq!(refresh.expose(), REFRESH.as_bytes());
        assert_eq!(email, "owner@example.com");

        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].line, "POST /token HTTP/1.1");
        assert_eq!(
            seen[0].header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        let body = form(&seen[0]);
        assert_eq!(pair(&body, "grant_type"), Some("authorization_code"));
        assert_eq!(pair(&body, "code"), Some("4/code"));
        assert_eq!(pair(&body, "code_verifier"), Some("verif"));
        assert_eq!(
            pair(&body, "client_id"),
            Some("cid.apps.googleusercontent.com")
        );
        assert_eq!(pair(&body, "client_secret"), Some(CLIENT_SECRET));
        assert_eq!(pair(&body, "redirect_uri"), Some("http://localhost/cb"));

        // No refresh token (or no email): refused, nothing leaked.
        let (root, _) = stub_replies(vec![json(
            200,
            serde_json::json!({"access_token": ACCESS, "expires_in": 3599, "id_token": id_token}),
        )]);
        let err = exchange_code(&endpoints(&root), &google(), "4/code", "verif", "http://l/")
            .unwrap_err();
        assert_eq!(err.code(), "remote");
        assert!(!err.to_string().contains(ACCESS));
    }

    #[cfg(unix)]
    #[test]
    fn token_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let secrets = dir.path().join("secrets");
        assert!(load_token(&secrets).unwrap().is_none());

        save_token(&secrets, &token()).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&secrets), 0o700);
        assert_eq!(mode(&secrets.join("drive.json")), 0o600);
        assert_eq!(
            std::fs::read_dir(&secrets).unwrap().count(),
            1,
            "no temporary file left"
        );

        let back = load_token(&secrets).unwrap().unwrap();
        assert_eq!(back.refresh_token.expose(), REFRESH.as_bytes());
        assert_eq!(back.email, "owner@example.com");
        assert_eq!(back.folder_id, "FOLDER");
        assert_eq!(back.connected_at, "2026-12-12T00:00:00Z");
        let debug = format!("{back:?}");
        assert!(!debug.contains(REFRESH), "{debug}");
        assert!(debug.contains("owner@example.com"), "{debug}");

        // A folder made loose by hand is tightened on the next save.
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o755)).unwrap();
        save_token(&secrets, &token()).unwrap();
        assert_eq!(mode(&secrets), 0o700);

        // A broken file is an error that does not quote it.
        std::fs::write(
            secrets.join("drive.json"),
            format!("{{\"refresh_token\": 5, \"x\": \"{REFRESH}\""),
        )
        .unwrap();
        let err = load_token(&secrets).err().unwrap().to_string();
        assert!(!err.contains(REFRESH), "{err}");

        delete_token(&secrets).unwrap();
        assert!(load_token(&secrets).unwrap().is_none());
        delete_token(&secrets).unwrap();
    }

    #[test]
    fn invalid_grant_maps_to_drive_unauthorized() {
        let revoked = json(
            400,
            serde_json::json!({"error": "invalid_grant",
                "error_description": "Token has been expired or revoked."}),
        );
        let (root, seen) = stub_replies(vec![revoked.clone()]);
        assert_eq!(
            drive(&root).list("").unwrap_err().code(),
            "drive_unauthorized"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "not retried");
        let body = form(&seen[0]);
        assert_eq!(pair(&body, "grant_type"), Some("refresh_token"));
        assert_eq!(pair(&body, "refresh_token"), Some(REFRESH));

        let (root, _) = stub_replies(vec![revoked]);
        let err = exchange_code(&endpoints(&root), &google(), "c", "v", "r").unwrap_err();
        assert_eq!(err.code(), "drive_unauthorized");

        // 401 again after a fresh access token.
        let unauthorized = api_error(401, "authError", "Invalid Credentials");
        let (root, seen) = stub_replies(vec![
            access_reply(),
            unauthorized.clone(),
            access_reply(),
            unauthorized,
        ]);
        assert_eq!(
            drive(&root).list("").unwrap_err().code(),
            "drive_unauthorized"
        );
        assert_eq!(seen.lock().unwrap().len(), 4);

        // Other token errors: `remote`, with every secret removed.
        let (root, _) = stub_replies(vec![json(
            401,
            serde_json::json!({"error": "invalid_client",
                "error_description": format!("bad {CLIENT_SECRET} for {REFRESH}")}),
        )]);
        let err = drive(&root).list("").unwrap_err();
        assert_eq!(err.code(), "remote");
        let text = err.to_string();
        assert!(text.contains("invalid_client"), "{text}");
        assert!(
            !text.contains(CLIENT_SECRET) && !text.contains(REFRESH),
            "{text}"
        );
    }

    #[test]
    fn expired_access_refreshes_once() {
        let empty = json(200, serde_json::json!({"files": []}));
        let (root, seen) = stub_replies(vec![
            access_reply(),
            empty.clone(),
            empty.clone(),
            api_error(401, "authError", "Invalid Credentials"),
            access_reply(),
            empty,
        ]);
        let drive = drive(&root);
        drive.list("").unwrap();
        drive.list("").unwrap(); // the access token is reused
        drive.list("").unwrap(); // 401: refreshed and sent again
        let seen = seen.lock().unwrap();
        let lines: Vec<String> = seen
            .iter()
            .map(|r| {
                r.line
                    .split(['?', ' '])
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(
            lines,
            vec![
                "POST /token",
                "GET /drive/v3/files",
                "GET /drive/v3/files",
                "GET /drive/v3/files",
                "POST /token",
                "GET /drive/v3/files",
            ]
        );
        assert_eq!(
            seen[1].header("authorization"),
            Some(format!("Bearer {ACCESS}").as_str())
        );

        // A token within a minute of its expiry is renewed before use.
        let short = json(
            200,
            serde_json::json!({"access_token": ACCESS, "expires_in": 30}),
        );
        let empty = json(200, serde_json::json!({"files": []}));
        let (root, seen) = stub_replies(vec![short.clone(), empty.clone(), short, empty]);
        let drive = self::drive(&root);
        drive.list("").unwrap();
        drive.list("").unwrap();
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn quota_error_maps_to_drive_quota() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pack");
        std::fs::write(&file, b"pack bytes").unwrap();
        let (root, seen) = stub_replies(vec![
            access_reply(),
            Reply::new(200, "").header("Location", "/upload/session?id=S1"),
            api_error(
                403,
                "storageQuotaExceeded",
                "The user's Drive storage quota has been exceeded.",
            ),
        ]);
        let err = drive(&root)
            .put("packs/a.tar", &file, 10, "00")
            .unwrap_err();
        assert_eq!(err.code(), "drive_quota");
        assert_eq!(seen.lock().unwrap().len(), 3);

        // A rate limit is retried as a network error.
        let (root, seen) = stub_replies(vec![
            access_reply(),
            api_error(403, "userRateLimitExceeded", "User Rate Limit Exceeded"),
            json(200, serde_json::json!({"files": []})),
        ]);
        assert!(drive(&root).list("").unwrap().is_empty());
        assert_eq!(seen.lock().unwrap().len(), 3);

        // Another 403: remote, not retried.
        let (root, seen) = stub_replies(vec![
            access_reply(),
            api_error(403, "insufficientFilePermissions", "no access"),
        ]);
        assert_eq!(drive(&root).list("").unwrap_err().code(), "remote");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn resumable_upload_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pack");
        let data: Vec<u8> = (0..20 * MIB).map(|i| (i % 251) as u8).collect();
        std::fs::write(&file, &data).unwrap();
        let sha: String = Sha256::digest(&data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let (root, seen) = stub_replies(vec![
            access_reply(),
            Reply::new(200, "").header("Location", "/upload/session?upload_id=S1"),
            Reply::new(308, "").header("Range", "bytes=0-8388607"),
            Reply::new(308, "").header("Range", "bytes=0-16777215"),
            json(200, serde_json::json!({"id": "FILEID", "size": "20971520"})),
        ]);
        UPLOAD_BUFFERS.set(0);
        let id = drive(&root)
            .put("packs/p.tar", &file, data.len() as u64, &sha)
            .unwrap();
        assert_eq!(id.as_deref(), Some("FILEID"));
        assert_eq!(UPLOAD_BUFFERS.get(), 1, "one buffer for every chunk");

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 5);
        let start = &seen[1];
        assert!(
            start.line.starts_with("POST /upload/drive/v3/files?"),
            "{}",
            start.line
        );
        assert_eq!(pair(&query(start), "uploadType"), Some("resumable"));
        assert_eq!(start.header("x-upload-content-length"), Some("20971520"));
        assert_eq!(
            start.header("authorization"),
            Some(format!("Bearer {ACCESS}").as_str())
        );
        let meta: serde_json::Value = serde_json::from_slice(&start.body).unwrap();
        assert_eq!(meta["name"], "packs__p.tar");
        assert_eq!(meta["parents"], serde_json::json!(["FOLDER"]));

        let ranges: Vec<&str> = seen[2..]
            .iter()
            .map(|r| r.header("content-range").unwrap())
            .collect();
        assert_eq!(
            ranges,
            vec![
                "bytes 0-8388607/20971520",
                "bytes 8388608-16777215/20971520",
                "bytes 16777216-20971519/20971520",
            ]
        );
        let mut sent = Vec::new();
        for req in &seen[2..] {
            assert_eq!(req.line, "PUT /upload/session?upload_id=S1 HTTP/1.1");
            assert!(req.body.len() <= 8 * MIB);
            sent.extend_from_slice(&req.body);
        }
        assert!(sent == data, "the chunks rebuild the file");
    }

    #[test]
    fn resumable_upload_resumes_after_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pack");
        let data: Vec<u8> = (0..9 * MIB).map(|i| (i % 7) as u8).collect();
        std::fs::write(&file, &data).unwrap();
        let (root, seen) = stub_replies(vec![
            access_reply(),
            Reply::new(200, "").header("Location", "/upload/session?upload_id=S2"),
            api_error(503, "backendError", "Backend Error"),
            Reply::new(308, "").header("Range", "bytes=0-8388607"),
            json(201, serde_json::json!({"id": "F2"})),
        ]);
        let id = drive(&root)
            .put("snapshots/s.db.gz.age", &file, data.len() as u64, "00")
            .unwrap();
        assert_eq!(id.as_deref(), Some("F2"));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 5, "the session is resumed, not restarted");
        assert_eq!(
            seen[2].header("content-range"),
            Some("bytes 0-8388607/9437184")
        );
        assert_eq!(seen[3].header("content-range"), Some("bytes */9437184"));
        assert!(seen[3].body.is_empty());
        assert_eq!(
            seen[4].header("content-range"),
            Some("bytes 8388608-9437183/9437184")
        );
        assert!(seen[4].body == data[8 * MIB..]);
    }

    #[test]
    fn list_pages_and_unflattens_names() {
        let (root, seen) = stub_replies(vec![
            access_reply(),
            json(
                200,
                serde_json::json!({"nextPageToken": "p/2", "files": [
                    {"id": "1", "name": "packs__a.tar", "size": "10"},
                    {"id": "9", "name": "snapshots__s.db", "size": "5"}]}),
            ),
            json(
                200,
                serde_json::json!({"files": [{"id": "2", "name": "packs__b.tar", "size": "20"}]}),
            ),
        ]);
        let entries = drive(&root).list("packs/").unwrap();
        assert_eq!(
            entries,
            vec![
                RemoteEntry {
                    name: "packs/a.tar".into(),
                    size: 10,
                    id: Some("1".into())
                },
                RemoteEntry {
                    name: "packs/b.tar".into(),
                    size: 20,
                    id: Some("2".into())
                },
            ]
        );
        let seen = seen.lock().unwrap();
        let first = query(&seen[1]);
        assert!(seen[1].line.starts_with("GET /drive/v3/files?"));
        assert_eq!(
            pair(&first, "q"),
            Some("'FOLDER' in parents and trashed = false")
        );
        assert_eq!(pair(&first, "pageSize"), Some("1000"));
        assert_eq!(
            pair(&first, "fields"),
            Some("nextPageToken,files(id,name,size)")
        );
        assert_eq!(pair(&first, "pageToken"), None);
        assert_eq!(pair(&query(&seen[2]), "pageToken"), Some("p/2"));
    }

    #[test]
    fn delete_is_permanent_call() {
        let (root, seen) = stub_replies(vec![
            access_reply(),
            Reply::new(204, ""),
            api_error(404, "notFound", "File not found: ID1."),
            // By name: looked up first; not there is fine.
            json(200, serde_json::json!({"files": []})),
        ]);
        let drive = drive(&root);
        drive.delete("packs/a.tar", Some("ID1")).unwrap();
        drive.delete("packs/a.tar", Some("ID1")).unwrap();
        drive.delete("packs/a.tar", None).unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1].line, "DELETE /drive/v3/files/ID1 HTTP/1.1");
        assert!(seen[1].body.is_empty());
        assert_eq!(seen[2].line, "DELETE /drive/v3/files/ID1 HTTP/1.1");
        assert_eq!(
            pair(&query(&seen[3]), "q"),
            Some("name = 'packs__a.tar' and 'FOLDER' in parents and trashed = false")
        );
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn get_streams_and_maps_missing() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let (root, seen) = stub_replies(vec![
            access_reply(),
            Reply::new(200, "pack bytes"),
            json(
                200,
                serde_json::json!({"files": [{"id": "ID7", "name": "packs__b.tar", "size": "3"}]}),
            ),
            Reply::new(200, "abc"),
            api_error(404, "notFound", "File not found"),
            json(200, serde_json::json!({"files": []})),
        ]);
        let drive = drive(&root);
        drive.get("packs/a.tar", Some("ID1"), &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"pack bytes");
        drive.get("packs/b.tar", None, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"abc");
        assert_eq!(
            drive
                .get("packs/a.tar", Some("ID1"), &out)
                .unwrap_err()
                .code(),
            "pack_missing"
        );
        assert!(!out.exists());
        assert_eq!(
            drive.get("packs/c.tar", None, &out).unwrap_err().code(),
            "pack_missing"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1].line, "GET /drive/v3/files/ID1?alt=media HTTP/1.1");
        assert_eq!(seen[3].line, "GET /drive/v3/files/ID7?alt=media HTTP/1.1");
        assert_eq!(seen.len(), 6, "a missing file is not retried");
    }

    #[test]
    fn get_hashed_streams_without_a_file() {
        let (root, seen) = stub_replies(vec![
            access_reply(),
            Reply::new(200, "pack bytes"),
            json(
                200,
                serde_json::json!({"files": [{"id": "ID7", "name": "packs__b.tar", "size": "3"}]}),
            ),
            Reply::new(200, "abc"),
            api_error(404, "notFound", "File not found"),
        ]);
        let drive = drive(&root);
        let digest = |bytes: &[u8]| {
            let mut sink = HashWriter::sink();
            sink.write_all(bytes).unwrap();
            sink.finish()
        };
        assert_eq!(
            drive.get_hashed("packs/a.tar", Some("ID1")).unwrap(),
            digest(b"pack bytes")
        );
        assert_eq!(
            drive.get_hashed("packs/b.tar", None).unwrap(),
            digest(b"abc")
        );
        assert_eq!(
            drive
                .get_hashed("packs/a.tar", Some("ID1"))
                .unwrap_err()
                .code(),
            "pack_missing"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1].line, "GET /drive/v3/files/ID1?alt=media HTTP/1.1");
        assert_eq!(seen[3].line, "GET /drive/v3/files/ID7?alt=media HTTP/1.1");
    }

    #[test]
    fn find_or_create_folder_reuses_existing() {
        let (root, seen) = stub_replies(vec![json(
            200,
            serde_json::json!({"files": [{"id": "F1", "name": "Featherpost backup"}]}),
        )]);
        assert_eq!(
            find_or_create_folder(&endpoints(&root), ACCESS).unwrap(),
            "F1"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].line.starts_with("GET /drive/v3/files?"));
        assert_eq!(
            pair(&query(&seen[0]), "q"),
            Some(
                "name='Featherpost backup' and mimeType='application/vnd.google-apps.folder' and trashed=false"
            )
        );
        assert_eq!(
            seen[0].header("authorization"),
            Some(format!("Bearer {ACCESS}").as_str())
        );

        let (root, seen) = stub_replies(vec![
            json(200, serde_json::json!({"files": []})),
            json(200, serde_json::json!({"id": "NEW"})),
        ]);
        assert_eq!(
            find_or_create_folder(&endpoints(&root), ACCESS).unwrap(),
            "NEW"
        );
        let seen = seen.lock().unwrap();
        assert!(
            seen[1].line.starts_with("POST /drive/v3/files"),
            "{}",
            seen[1].line
        );
        let meta: serde_json::Value = serde_json::from_slice(&seen[1].body).unwrap();
        assert_eq!(meta["name"], "Featherpost backup");
        assert_eq!(meta["mimeType"], "application/vnd.google-apps.folder");
    }

    #[test]
    fn revoke_posts_token_and_ignores_errors() {
        let (root, seen) = stub_replies(vec![json(
            400,
            serde_json::json!({"error": "invalid_token"}),
        )]);
        revoke(&endpoints(&root), REFRESH);
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].line, "POST /revoke HTTP/1.1");
        assert_eq!(pair(&form(&seen[0]), "token"), Some(REFRESH));

        // Nothing listening: still no panic, no error.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let root = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        revoke(&endpoints(&root), REFRESH);
    }
}
