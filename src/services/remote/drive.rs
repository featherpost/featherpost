//! Google Drive destination: the client over the Drive v3 REST API. The
//! connection (OAuth, `drive.json`) is in `drive_connect`, the HTTP side
//! both share in `drive_api`.
//!
//! Every backup file lives flat in one folder the app created
//! ("Featherpost backup"), named with `/` replaced by `__`. Uploads are
//! resumable, in 8 MiB chunks from one reused buffer. The access token is
//! kept in memory only and refreshed on expiry or on a `401`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::drive_api::{FileItem, FileList, Reply, check, endpoint, escape_q, read_json, reply};
use super::drive_connect::{Access, DriveEndpoints, DriveToken, refresh_access};
use super::{BackupError, Remote, RemoteEntry, retry_with};
use crate::config::GoogleClient;
use crate::services::backup::crypt::HashWriter;

/// The Drive folder every backup file goes into.
pub const FOLDER_NAME: &str = "Featherpost backup";
pub(super) const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
/// One upload chunk (a multiple of the 256 KiB Drive requires).
pub const CHUNK: usize = 8 * 1024 * 1024;
const BUF: usize = 64 * 1024;

/// The Drive name of a remote name: flat, `/` → `__`.
fn flatten(name: &str) -> String {
    name.replace('/', "__")
}

fn unflatten(name: &str) -> String {
    name.replace("__", "/")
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
            agent: crate::services::http_client::agent(),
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
                    // A partial download is useless; the error is returned.
                    let _ = std::fs::remove_file(to);
                }
                result
            })
        });
        if result.is_err() {
            // A partial download is useless; the error is returned.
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
pub(super) mod tests {
    use sha2::{Digest, Sha256};

    use super::super::drive_connect::exchange_code;
    use super::super::stub::{Recorded, Reply, stub_replies};
    use super::*;
    use crate::config::Secret;

    pub(in super::super) const CLIENT_SECRET: &str = "GOCSPX-client-secret-1";
    pub(in super::super) const REFRESH: &str = "1//refresh-token-xyz";
    pub(in super::super) const ACCESS: &str = "ya29.access-token-abc";
    const MIB: usize = 1024 * 1024;

    pub(in super::super) fn endpoints(root: &url::Url) -> DriveEndpoints {
        DriveEndpoints {
            auth: format!("{root}auth"),
            token: format!("{root}token"),
            api: format!("{root}drive/v3"),
            upload: format!("{root}upload/drive/v3"),
            revoke: format!("{root}revoke"),
        }
    }

    pub(in super::super) fn google() -> GoogleClient {
        GoogleClient {
            client_id: "cid.apps.googleusercontent.com".into(),
            client_secret: Secret::new(CLIENT_SECRET),
        }
    }

    pub(in super::super) fn token() -> DriveToken {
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

    pub(in super::super) fn json(status: u16, value: serde_json::Value) -> Reply {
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
    pub(in super::super) fn query(req: &Recorded) -> Vec<(String, String)> {
        let target = req.line.split(' ').nth(1).unwrap();
        url::Url::parse(&format!("http://x{target}"))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    pub(in super::super) fn pair<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
        pairs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub(in super::super) fn form(req: &Recorded) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&req.body)
            .into_owned()
            .collect()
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
}
