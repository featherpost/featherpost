//! Connecting Google Drive: the endpoints, the OAuth flow (PKCE, code
//! exchange, access tokens, revoke), the backup folder, and `drive.json`,
//! the saved connection.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use super::drive::{FOLDER_MIME, FOLDER_NAME};
use super::drive_api::{FileItem, FileList, check, endpoint, escape_q, read_json, reply};
use super::with_retry;
use crate::config::{GoogleClient, Secret};
use crate::services::backup_error::BackupError;
pub use crate::services::google::Pkce;

/// The OAuth scope: only files the app created, plus the account email.
pub const SCOPE: &str = "https://www.googleapis.com/auth/drive.file openid email";
const TOKEN_FILE: &str = "drive.json";
/// An access token is renewed this long before Google says it expires.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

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
        // The error below is the one that matters.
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

/// A fresh PKCE pair (see [`crate::services::google::pkce`]). `Io` when the
/// OS random number generator fails.
pub fn pkce() -> Result<Pkce, BackupError> {
    crate::services::google::pkce().map_err(|e| BackupError::Io(e.to_string()))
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
        &crate::services::http_client::agent(),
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
    refresh_access(&crate::services::http_client::agent(), ep, client, refresh).map(|a| a.token)
}

/// The id of the "Featherpost backup" folder, created when missing.
pub fn find_or_create_folder(ep: &DriveEndpoints, access: &str) -> Result<String, BackupError> {
    let agent = crate::services::http_client::agent();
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
    match crate::services::http_client::agent()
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
pub(super) struct Access {
    pub token: String,
    pub until: Instant,
}

pub(super) fn refresh_access(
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

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    use super::super::drive::tests::{
        ACCESS, CLIENT_SECRET, REFRESH, endpoints, form, google, json, pair, query, token,
    };
    use super::super::stub::stub_replies;
    use super::*;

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

        let a = pkce().unwrap();
        let b = pkce().unwrap();
        assert_ne!(a.verifier, b.verifier);
        assert!((43..=64).contains(&a.verifier.len()), "{}", a.verifier);
        assert!(
            a.verifier
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        assert_eq!(
            a.challenge,
            crate::services::google::challenge_of(&a.verifier)
        );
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
