//! Import sessions on disk: `DATA_DIR/tmp/import-<id>/` with `meta.json`,
//! `upload.<ext>`, `files/…` and `report.json`. No table: a session is
//! temporary by nature, and the sweep removes it after 24 hours.

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use super::{Created, Kind, Report, SESSION_TTL, Target};
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access, staging};

pub(super) const META: &str = "meta.json";
pub(super) const REPORT: &str = "report.json";
pub(super) const FILES: &str = "files";
const PREFIX: &str = "import-";

/// Where a session is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    /// Created; the upload is being written.
    Uploading,
    /// Analysed; the report is ready.
    Open,
    /// The draft exists; only `meta.json` is left.
    Confirmed,
}

/// The Markdown files and images unpacked into `files/`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Unpacked {
    /// Paths below `files/`, as in the upload (plus added images).
    pub files: Vec<String>,
    /// Paths of the upload not unpacked because of their type, sorted.
    pub skipped: Vec<String>,
}

/// `meta.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Meta {
    pub owner: i64,
    /// RFC 3339 (UTC).
    pub created_at: String,
    pub state: State,
    #[serde(default)]
    pub target: Target,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
    /// Lower-case extension of the upload (`md`, `markdown`, `html`,
    /// `htm`, `zip`); the upload is `upload.<ext>`.
    #[serde(default)]
    pub ext: String,
    #[serde(default)]
    pub kind: Option<Kind>,
    #[serde(default)]
    pub entry: Option<String>,
    /// The automatic entry rule had to pick among several files.
    #[serde(default)]
    pub auto_several: bool,
    /// The admin chose the entry.
    #[serde(default)]
    pub entry_chosen: bool,
    #[serde(default)]
    pub candidates: Vec<String>,
    #[serde(default)]
    pub file_count: u64,
    /// Set once a Markdown bundle (or file) is unpacked.
    #[serde(default)]
    pub unpacked: Option<Unpacked>,
    #[serde(default)]
    pub client_skipped: Vec<String>,
    /// Files of the last "add images" upload that matched nothing.
    #[serde(default)]
    pub unused_added: Vec<String>,
    #[serde(default)]
    pub created: Option<Created>,
}

impl Meta {
    pub(super) fn new(owner: i64, now: jiff::Timestamp) -> Self {
        Self {
            owner,
            created_at: now.to_string(),
            state: State::Uploading,
            target: Target::Post,
            name: String::new(),
            size: 0,
            sha256: String::new(),
            ext: String::new(),
            kind: None,
            entry: None,
            auto_several: false,
            entry_chosen: false,
            candidates: Vec::new(),
            file_count: 0,
            unpacked: None,
            client_skipped: Vec::new(),
            unused_added: Vec::new(),
            created: None,
        }
    }

    pub(super) fn created_at(&self) -> Option<jiff::Timestamp> {
        self.created_at.parse().ok()
    }

    /// Past its lifetime at `now` (an unreadable time counts as expired).
    pub(super) fn expired(&self, now: jiff::Timestamp) -> bool {
        self.created_at()
            .is_none_or(|created| now.duration_since(created) >= SESSION_TTL)
    }

    /// The stored upload.
    pub(super) fn upload_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("upload.{}", self.ext))
    }
}

/// Whether `id` has the form of a session id: 32 lowercase hex characters.
pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The folder of session `id` (checked with [`valid_id`] first).
pub(super) fn dir_of(tmp_dir: &Path, id: &str) -> PathBuf {
    tmp_dir.join(format!("{PREFIX}{id}"))
}

pub(super) fn new_id() -> String {
    crate::security::tokens::random_hex()[..32].to_string()
}

pub(super) fn read_meta(dir: &Path) -> anyhow::Result<Meta> {
    let path = dir.join(META);
    let text = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_slice(&text).with_context(|| format!("cannot parse {}", path.display()))
}

/// Write `value` as JSON to `dir/name`, replacing it in one step.
fn write_json(dir: &Path, name: &str, value: &impl Serialize) -> anyhow::Result<()> {
    let tmp = dir.join(format!("{name}.part"));
    let target = dir.join(name);
    let text = serde_json::to_vec(value).context("cannot encode session data")?;
    std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, &target).with_context(|| format!("cannot write {}", target.display()))
}

pub(super) fn write_meta(dir: &Path, meta: &Meta) -> anyhow::Result<()> {
    write_json(dir, META, meta)
}

pub(super) fn write_report(dir: &Path, report: &Report) -> anyhow::Result<()> {
    write_json(dir, REPORT, report)
}

pub(super) fn read_report(dir: &Path) -> anyhow::Result<Report> {
    let path = dir.join(REPORT);
    let text = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_slice(&text).with_context(|| format!("cannot parse {}", path.display()))
}

/// Who asks for a session.
#[derive(Clone, Copy, Debug)]
pub(super) struct Caller {
    id: i64,
    manages_blog: bool,
}

impl Caller {
    pub(super) fn of(actor: &User) -> Self {
        Self {
            id: actor.id,
            manages_blog: access::can(actor, Perm::BlogManage),
        }
    }

    /// Whether the session is the caller's and they may (still) use it: one
    /// for a special page is only for those who manage the blog.
    pub(super) fn may_open(self, meta: &Meta) -> bool {
        meta.owner == self.id && (meta.target.page().is_none() || self.manages_blog)
    }
}

/// The session `id` of `caller`, alive at `now`: `NotFound` for a malformed
/// or unknown id, a session they may not open, or an expired one (removed).
pub(super) fn load(
    tmp_dir: &Path,
    caller: Caller,
    id: &str,
    now: jiff::Timestamp,
) -> Result<(PathBuf, Meta), ServiceError> {
    if !valid_id(id) {
        return Err(ServiceError::NotFound);
    }
    let dir = dir_of(tmp_dir, id);
    let Ok(meta) = read_meta(&dir) else {
        return Err(ServiceError::NotFound);
    };
    if !caller.may_open(&meta) {
        return Err(ServiceError::NotFound);
    }
    if meta.expired(now) {
        staging::remove_dir(&dir);
        return Err(ServiceError::NotFound);
    }
    Ok((dir, meta))
}

/// Every session folder in `tmp_dir`: (id, folder). Only real folders
/// named `import-<id>`; links are never followed.
pub(super) fn list(tmp_dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(tmp_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?.strip_prefix(PREFIX)?;
            if !valid_id(id) {
                return None;
            }
            let path = entry.path();
            path.symlink_metadata()
                .ok()
                .filter(|m| m.is_dir())
                .map(|_| (id.to_string(), path))
        })
        .collect()
}

/// Remove everything in a confirmed session's folder but `meta.json`.
pub(super) fn keep_only_meta(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name() == META {
            continue;
        }
        let path = entry.path();
        let removed = match path.symlink_metadata() {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&path),
            _ => std::fs::remove_file(&path),
        };
        if let Err(err) = removed {
            tracing::warn!(path = %path.display(), error = %err, "cannot clean an import session");
        }
    }
}

/// Remove the sessions in `tmp_dir` that are past their lifetime at `now`
/// (by `meta.json`'s `created_at`; a folder without a readable one by its
/// modification time). Returns the number removed.
pub(super) fn sweep(tmp_dir: &Path, now: jiff::Timestamp) -> u64 {
    let mut removed = 0;
    for (_, dir) in list(tmp_dir) {
        let expired = match read_meta(&dir) {
            Ok(meta) => meta.expired(now),
            Err(_) => dir
                .symlink_metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|mtime| jiff::Timestamp::try_from(mtime).ok())
                .is_none_or(|mtime| now.duration_since(mtime) >= SESSION_TTL),
        };
        if !expired {
            continue;
        }
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                tracing::info!(path = %dir.display(), "removed an expired import session");
                removed += 1;
            }
            Err(err) => {
                tracing::warn!(path = %dir.display(), error = %err, "cannot remove an import session");
            }
        }
    }
    removed
}
