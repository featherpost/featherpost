//! The HTTP side the Drive client and the Drive connection share: one
//! answer as the client reads it, Google's errors mapped to backup errors,
//! bounded JSON answers, endpoint URLs and Drive's file listing.

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::services::backup_error::BackupError;

/// Longest error or JSON answer read into memory.
const ERROR_BODY_MAX: u64 = 64 * 1024;
const JSON_BODY_MAX: u64 = 16 * 1024 * 1024;

/// The parts of an answer the client uses.
pub(super) struct Reply {
    pub status: u16,
    pub location: Option<String>,
    pub range: Option<String>,
    pub body: ureq::Body,
}

/// Run a ureq call (`?` on a transport error) into a [`Reply`].
macro_rules! reply {
    ($call:expr) => {{
        let response = $call.map_err($crate::services::remote::drive_api::transport)?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let (location, range) = (header("location"), header("range"));
        $crate::services::remote::drive_api::Reply {
            status: response.status().as_u16(),
            location,
            range,
            body: response.into_body(),
        }
    }};
}
pub(super) use reply;

pub(super) fn transport(err: ureq::Error) -> BackupError {
    super::transport("Google Drive", err)
}

/// The body of a 2xx answer, or the error it maps to; `secrets` are
/// removed from any text kept.
pub(super) fn check(reply: Reply, secrets: &[&str]) -> Result<ureq::Body, BackupError> {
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
pub(super) fn read_json<T: DeserializeOwned>(
    body: ureq::Body,
    who: &str,
) -> Result<T, BackupError> {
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
pub(super) fn endpoint(
    base: &str,
    segments: &[&str],
    query: &[(&str, &str)],
) -> Result<String, BackupError> {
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
pub(super) fn escape_q(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

#[derive(Deserialize)]
pub(super) struct FileList {
    #[serde(default)]
    pub files: Vec<FileItem>,
    #[serde(rename = "nextPageToken")]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct FileItem {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Drive sends sizes as strings.
    pub size: Option<String>,
}
