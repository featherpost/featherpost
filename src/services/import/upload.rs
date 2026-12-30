//! Step 1: open a session, take the upload and analyse it into a report.

use std::path::{Path, PathBuf};

use anyhow::Context;
use tokio::sync::SemaphorePermit;

use crate::repo;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::html_posts::{self, HTML_FILE_MAX};
use crate::services::slugs::valid_slug;
use crate::services::users::User;
use crate::services::{ServiceError, staging};

use super::entry::{base_name, extension, is_html};
use super::session::{FILES, Meta, State};
use super::{
    ACCEPTED_EXTENSIONS, IMPORT_UPLOAD_MAX, ImportParts, Kind, MAX_OPEN_SESSIONS, MD_FILE_MAX,
    SKIPPED_FIELD_MAX_BYTES, SKIPPED_FIELD_MAX_LINES, Target, analyse, blocking, internal, session,
};
use super::{entry, refused};

#[cfg(test)]
use super::testing::{ConfirmHook, HookGuard};

/// A new session folder, before its upload is written. Pass it to
/// [`start`], or [`SessionDir::discard`] it.
#[derive(Debug)]
pub struct SessionDir {
    id: String,
    dir: PathBuf,
}

impl SessionDir {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Where to write an upload named `name`: `upload.<ext>` in the
    /// session; `error.import_type` for a type that is not accepted.
    pub fn upload_path(&self, name: &str) -> Result<PathBuf, ServiceError> {
        Ok(self.dir.join(format!("upload.{}", accepted_ext(name)?)))
    }

    /// Remove the session (an upload refused before [`start`]).
    pub async fn discard(self) {
        let dir = self.dir;
        // Cleanup only: a folder left behind goes with the next temporary-folder sweep.
        let _ = tokio::task::spawn_blocking(move || staging::remove_dir(&dir)).await;
    }
}

/// An upload written into a session by the web layer.
#[derive(Clone, Debug)]
pub struct UploadFile {
    /// The file name the browser sent.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    /// SHA-256 of the bytes, lowercase hex.
    pub sha256: String,
}

/// The lower-case extension of an upload name when it is accepted.
pub(super) fn accepted_ext(name: &str) -> Result<String, ServiceError> {
    let ext = extension(base_name(name));
    if ACCEPTED_EXTENSIONS.contains(&ext.as_str()) {
        Ok(ext)
    } else {
        Err(refused("error.import_type"))
    }
}

/// The browser's list of skipped files, trimmed to the field's limits.
pub(super) fn clean_skipped(lines: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut bytes = 0;
    for line in lines.into_iter().take(SKIPPED_FIELD_MAX_LINES) {
        let line: String = line
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(500)
            .collect();
        if line.is_empty() {
            continue;
        }
        bytes += line.len();
        if bytes > SKIPPED_FIELD_MAX_BYTES {
            break;
        }
        out.push(line);
    }
    out
}

/// Open a new session for `actor` and return its folder, where the web
/// layer writes the upload ([`SessionDir::upload_path`]). Expired
/// sessions of the user are removed, and the oldest unfinished ones so
/// that at most [`MAX_OPEN_SESSIONS`] remain with the new one. `permit`
/// is the upload slot, held by the blocking work and given back (then
/// handed to [`start`]): no other session is being analysed or confirmed
/// while one is removed, even when the request is dropped meanwhile.
pub async fn new_session(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
) -> Result<(SessionDir, SemaphorePermit<'static>), ServiceError> {
    let (tmp, owner, now) = (parts.tmp_dir.clone(), actor.id, jiff::Timestamp::now());
    let (result, permit) = blocking(move || {
        let result = new_session_blocking(&tmp, owner, now);
        (result, permit)
    })
    .await?;
    result.map(|session| (session, permit))
}

fn new_session_blocking(
    tmp: &Path,
    owner: i64,
    now: jiff::Timestamp,
) -> Result<SessionDir, ServiceError> {
    session_hook(tmp);
    std::fs::create_dir_all(tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
    let mut mine = Vec::new();
    for (_, dir) in session::list(tmp) {
        let Ok(meta) = session::read_meta(&dir) else {
            continue;
        };
        if meta.owner != owner {
            continue;
        }
        if meta.expired(now) {
            staging::remove_dir(&dir);
        } else if meta.state != State::Confirmed {
            mine.push((meta.created_at().unwrap_or(now), dir));
        }
    }
    mine.sort();
    while mine.len() >= MAX_OPEN_SESSIONS {
        let (_, oldest) = mine.remove(0);
        staging::remove_dir(&oldest);
    }
    let id = session::new_id();
    let dir = session::dir_of(tmp, &id);
    std::fs::create_dir(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    if let Err(err) = session::write_meta(&dir, &Meta::new(owner, now)) {
        staging::remove_dir(&dir);
        return Err(err.into());
    }
    Ok(SessionDir { id, dir })
}

/// Analyse the upload written into `session` and store its report; returns
/// the session id. The kind and entry come from the file list (a single
/// file, or the zip's names); a Markdown bundle is unpacked into `files/`
/// (allowed files only). `client_skipped` lists the files the browser left
/// out. Any refusal removes the session. `permit` is the heavy upload
/// slot, held by the blocking work. For an `actor` who may not import HTML
/// a single HTML file, or a zip with no Markdown file, is refused
/// (`import.html_not_allowed`), and a zip's entry is chosen among its
/// Markdown files. An upload for a special page (`target`) by anyone who does
/// not manage the blog is `NotFound`. The portfolio takes HTML only: a
/// Markdown file (`error.import_portfolio_md`) or a zip without an HTML
/// page (`error.import_portfolio_no_entry`) is refused, and a zip's entry is
/// chosen among its HTML files.
pub async fn start(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    session: SessionDir,
    upload: UploadFile,
    client_skipped: Vec<String>,
    target: Target,
) -> Result<String, ServiceError> {
    if target.page().is_some() && !access::can(actor, Perm::BlogManage) {
        session.discard().await;
        return Err(ServiceError::NotFound);
    }
    let SessionDir { id, dir } = session;
    let (owner, tz, now) = (actor.id, parts.site_tz.clone(), jiff::Timestamp::now());
    let html_allowed = access::can(actor, Perm::ImportHtml);
    let work_dir = dir.clone();
    let (result, _permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let started = start_blocking(
            &work_dir,
            owner,
            html_allowed,
            target,
            &upload,
            client_skipped,
        );
        let result = started.and_then(|meta| {
            let analysis = analyse::analyse(&work_dir, &meta, &tz, now)?;
            Ok((meta, analysis))
        });
        if result.is_err() {
            staging::remove_dir(&work_dir);
        }
        (result, permit)
    })
    .await
    .map_err(internal)?;
    let (meta, analysis) = result?;
    let stored = finish_analysis(parts, actor, &dir, meta, analysis).await;
    if stored.is_err() {
        let dir = dir.clone();
        // Cleanup only: a folder left behind goes with the next temporary-folder sweep.
        let _ = blocking(move || staging::remove_dir(&dir)).await;
    }
    stored.map(|()| id)
}

fn start_blocking(
    dir: &Path,
    owner: i64,
    html_allowed: bool,
    target: Target,
    upload: &UploadFile,
    client_skipped: Vec<String>,
) -> Result<Meta, ServiceError> {
    let mut meta = session::read_meta(dir)?;
    if meta.owner != owner || meta.state != State::Uploading {
        return Err(ServiceError::NotFound);
    }
    let name = base_name(&upload.name).to_string();
    let ext = accepted_ext(&name)?;
    let html_only = target == Target::Portfolio;
    if html_only && matches!(ext.as_str(), "md" | "markdown") {
        return Err(refused("error.import_portfolio_md"));
    }
    meta.target = target;
    meta.ext = ext.clone();
    let stored = meta.upload_path(dir);
    if upload.path != stored {
        std::fs::rename(&upload.path, &stored)
            .with_context(|| format!("cannot move the upload to {}", stored.display()))?;
    }
    let size = std::fs::metadata(&stored)
        .with_context(|| format!("cannot read {}", stored.display()))?
        .len();
    if size > IMPORT_UPLOAD_MAX {
        return Err(refused("error.import_too_large"));
    }
    meta.name = name.clone();
    meta.size = size;
    meta.sha256 = upload.sha256.clone();
    meta.client_skipped = clean_skipped(client_skipped);
    let files_dir = dir.join(FILES);
    match ext.as_str() {
        "md" | "markdown" => {
            if size > MD_FILE_MAX as u64 {
                return Err(refused("error.import_md_too_large"));
            }
            let entry = entry::entry_name(&name);
            std::fs::create_dir_all(&files_dir)
                .with_context(|| format!("cannot create {}", files_dir.display()))?;
            std::fs::copy(&stored, files_dir.join(&entry))
                .with_context(|| format!("cannot copy {}", stored.display()))?;
            meta.kind = Some(Kind::Markdown);
            meta.candidates = vec![entry.clone()];
            meta.unpacked = Some(session::Unpacked {
                files: vec![entry.clone()],
                skipped: Vec::new(),
            });
            meta.entry = Some(entry);
            meta.file_count = 1;
        }
        "html" | "htm" => {
            if !html_allowed {
                return Err(refused("import.html_not_allowed"));
            }
            if size > HTML_FILE_MAX as u64 {
                return Err(refused("error.html_file_too_large"));
            }
            meta.kind = Some(Kind::Html);
            meta.entry = Some("index.html".to_string());
            meta.candidates = vec!["index.html".to_string()];
            meta.file_count = 1;
        }
        _ => {
            let file = std::fs::File::open(&stored)
                .with_context(|| format!("cannot open {}", stored.display()))?;
            let listing = fp_theme::archive::list_zip(
                std::io::BufReader::new(file),
                &html_posts::HTML_ZIP_LIMITS,
            )?;
            meta.file_count = listing.len() as u64;
            // A path equal to an earlier one but for case is not unpacked
            // (see `unpack_markdown`), so it is no entry choice either.
            let mut listing = entry::without_case_twins(listing);
            if html_only {
                // The other files stay in the bundle; they are no choice.
                listing.retain(|path| is_html(path));
            }
            // Someone who may not import HTML gets a Markdown entry or none.
            let choosable: Vec<String> = listing
                .iter()
                .filter(|path| html_allowed || !is_html(path))
                .cloned()
                .collect();
            let (kind, entry, several) = entry::choose_entry(&choosable).ok_or_else(|| {
                if listing.iter().any(|path| is_html(path)) && !html_allowed {
                    refused("import.html_not_allowed")
                } else if html_only {
                    refused("error.import_portfolio_no_entry")
                } else {
                    refused("error.import_no_entry")
                }
            })?;
            meta.candidates = entry::candidates(&listing);
            meta.kind = Some(kind);
            meta.entry = Some(entry);
            meta.auto_several = several;
            if kind == Kind::Markdown {
                meta.unpacked = Some(entry::unpack_markdown(&stored, &files_dir)?);
            }
        }
    }
    Ok(meta)
}

/// Add the database checks to an analysis (the front matter slug) and, for
/// an `actor` who may not import HTML, the warning that the HTML entries
/// are refused; then store the report and the session as open.
pub(super) async fn finish_analysis(
    parts: &ImportParts<'_>,
    actor: &User,
    dir: &Path,
    mut meta: Meta,
    analysis: analyse::Analysis,
) -> Result<(), ServiceError> {
    let mut report = analysis.report;
    if !access::can(actor, Perm::ImportHtml) && meta.candidates.iter().any(|c| is_html(c)) {
        report.warnings.push("import.html_not_allowed".to_string());
    }
    if let Some(slug) = analysis.front_slug {
        if !valid_slug(&slug) {
            report.warnings.push("import.warn_slug_invalid".to_string());
        } else if repo::posts::slug_taken(&parts.db.read, &slug, None).await? {
            report.warnings.push("import.warn_slug_taken".to_string());
        }
    }
    meta.state = State::Open;
    let dir = dir.to_path_buf();
    blocking(move || {
        session::write_report(&dir, &report)?;
        session::write_meta(&dir, &meta)
    })
    .await??;
    Ok(())
}

#[cfg(test)]
static SESSION_HOOK: std::sync::Mutex<Option<ConfirmHook>> = std::sync::Mutex::new(None);

/// Test seam: run `hook` first in `new_session`'s blocking work, for the
/// sessions' folder `tmp` only, until the guard is dropped.
#[cfg(test)]
async fn set_session_hook(tmp: &Path, hook: ConfirmHook) -> HookGuard {
    let store = |hook| *SESSION_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    HookGuard::set(store, tmp, hook).await
}

/// Does nothing outside unit tests.
pub(super) fn session_hook(_tmp: &Path) {
    #[cfg(test)]
    {
        let hook = SESSION_HOOK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(_tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use super::super::testing::{parts_of, setup};

    /// A request dropped while `new_session` removes the user's old
    /// sessions does not free the slot before that work ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_new_session_keeps_the_slot_until_its_cleanup_ends() {
        use std::sync::{Mutex, mpsc};

        let root = tempfile::tempdir().unwrap();
        let (db, actor) = setup(root.path()).await;
        let tmp = root.path().join("tmp");

        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, release_rx) = (Mutex::new(started_tx), Mutex::new(release_rx));
        let hook = set_session_hook(
            &tmp,
            Arc::new(move |_: &Path| {
                started_tx.lock().unwrap().send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }),
        )
        .await;
        let request = tokio::spawn({
            let (db, actor) = (db.clone(), actor.clone());
            let root = root.path().to_path_buf();
            async move {
                let permit = staging::upload_permit().await;
                new_session(&parts_of(&db, &root), &actor, permit)
                    .await
                    .map(|(session, _permit)| session.id)
            }
        });
        // A session refused before the hook would never send: fail, not hang.
        tokio::task::spawn_blocking(move || {
            started_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("new_session never reached its hook (refused early?)")
        })
        .await
        .unwrap();
        request.abort();
        let _ = request.await;
        let held = staging::try_upload_permit().is_none();
        release_tx.send(()).unwrap();
        let permit =
            tokio::time::timeout(std::time::Duration::from_secs(10), staging::upload_permit())
                .await;
        drop(hook);
        drop(permit.expect("new_session never released the slot"));
        assert!(held, "the slot was freed while the cleanup was running");
    }
}
