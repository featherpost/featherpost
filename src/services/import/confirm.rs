//! Step 3: create the draft, or the About page's content, from an analysed
//! session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use tokio::sync::SemaphorePermit;

use crate::db::Db;
use crate::render::i18n::{Locale, translate};
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::html_posts;
use crate::services::media::{self, Stored};
use crate::services::posts;
use crate::services::users::User;
use crate::services::{ClearPages, ServiceError, staging};

use super::content::put_content;
use super::lifecycle::load_open;
use super::session::{Caller, FILES, Meta, State};
use super::{Created, ImportParts, Kind, Outcome, analyse, blocking, internal, session};
use super::{images, refused};

#[cfg(test)]
use super::testing::{ConfirmHook, HookGuard};

/// Create the draft of session `id`. Markdown: the images found are
/// stored, then the post, its media rows and references and the audit
/// row are written in one transaction; missing images become boxes
/// labelled in `locale`. HTML: an HTML post through `html_posts`, with the
/// chosen entry. The session then keeps only its `meta.json`, so a second
/// confirm returns the same draft. An HTML session of an `actor` who may
/// not import HTML is refused (`import.html_not_allowed`).
///
/// A session for the About page makes the content the page's instead (see
/// `posts::about`) and clears the page cache, since the page may be live.
///
/// The work runs in a task of its own that owns `permit` (the upload
/// slot) until the session is marked: a caller that goes away (the client
/// disconnects) does not stop it half-way, and a second confirm of the
/// same session waits for the slot and then finds it confirmed.
pub async fn confirm(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    id: &str,
    locale: Locale,
) -> Result<Created, ServiceError> {
    let job = ConfirmJob {
        db: parts.db.clone(),
        tmp_dir: parts.tmp_dir.clone(),
        media_dir: parts.media_dir.clone(),
        pages_dir: parts.pages_dir.clone(),
        pages: parts.pages.clone(),
        site_tz: parts.site_tz.clone(),
        actor: actor.clone(),
        id: id.to_string(),
        locale,
    };
    tokio::spawn(job.run(permit)).await.map_err(internal)?
}

/// What a confirm needs, owned, so it can run in its own task.
struct ConfirmJob {
    db: Db,
    tmp_dir: PathBuf,
    media_dir: PathBuf,
    pages_dir: PathBuf,
    pages: Arc<dyn ClearPages>,
    site_tz: jiff::tz::TimeZone,
    actor: User,
    id: String,
    locale: Locale,
}

impl ConfirmJob {
    async fn run(self, permit: SemaphorePermit<'static>) -> Result<Created, ServiceError> {
        let parts = ImportParts {
            db: &self.db,
            tmp_dir: self.tmp_dir.clone(),
            media_dir: self.media_dir.clone(),
            pages_dir: self.pages_dir.clone(),
            pages: self.pages.clone(),
            site_tz: self.site_tz.clone(),
        };
        confirm_holding(&parts, &self.actor, permit, &self.id, self.locale).await
    }
}

/// [`confirm`]'s work; `permit` is held until the session is marked.
async fn confirm_holding(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    id: &str,
    locale: Locale,
) -> Result<Created, ServiceError> {
    let (dir, meta) = match load_open(parts, actor, id).await {
        Err(ServiceError::Conflict("confirmed")) => {
            let (tmp, caller, id) = (parts.tmp_dir.clone(), Caller::of(actor), id.to_string());
            return blocking(move || {
                let (_, meta) = session::load(&tmp, caller, &id, jiff::Timestamp::now())?;
                meta.created
                    .ok_or_else(|| internal("confirmed import session without its draft"))
            })
            .await?;
        }
        other => other?,
    };
    let (created, _permit) = match meta.kind {
        Some(Kind::Html) => {
            if !access::can(actor, Perm::ImportHtml) {
                return Err(refused("import.html_not_allowed"));
            }
            confirm_html(parts, actor, permit, &dir, &meta).await?
        }
        _ => {
            access::require(actor, Perm::ImportText)?;
            confirm_markdown(parts, actor, permit, &dir, &meta, locale).await?
        }
    };
    // A new draft changes nothing readers see; a special page may be live.
    if meta.target.page().is_some() {
        parts.pages.clear_pages();
    }
    let mut meta = meta;
    meta.state = State::Confirmed;
    meta.created = Some(created);
    let marked = blocking(move || {
        let written = session::write_meta(&dir, &meta);
        if written.is_ok() {
            session::keep_only_meta(&dir);
        }
        written
    })
    .await;
    if let Err(err) = marked.map_err(anyhow::Error::from).and_then(|r| r) {
        // The draft exists; a retry could make a second one (accepted).
        tracing::error!(error = %err, post_id = created.post_id, "cannot mark an import as confirmed");
    }
    Ok(created)
}

fn import_detail(meta: &Meta, stored: u32, missing: u32, external: u32) -> serde_json::Value {
    json!({
        "name": meta.name,
        "entry": meta.entry,
        "sha256": meta.sha256,
        "images_stored": stored,
        "images_missing": missing,
        "images_external": external,
    })
}

async fn confirm_html(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    dir: &Path,
    meta: &Meta,
) -> Result<(Created, SemaphorePermit<'static>), ServiceError> {
    let upload = meta.upload_path(dir);
    let entry = (meta.ext == "zip")
        .then_some(meta.entry.as_deref())
        .flatten();
    let (html, detail) = (parts.html(), import_detail(meta, 0, 0, 0));
    let (post_id, permit) = match meta.target.page() {
        None => {
            html_posts::create_from_path(
                &html,
                actor,
                permit,
                &meta.name,
                &upload,
                entry,
                Some(detail),
            )
            .await?
        }
        Some(page) => {
            html_posts::put_page(
                &html, actor, page, permit, &meta.name, &upload, entry, detail,
            )
            .await?
        }
    };
    let created = Created {
        post_id,
        target: meta.target,
        kind: Kind::Html,
        images_stored: 0,
        images_missing: 0,
        images_external: 0,
    };
    Ok((created, permit))
}

/// A Markdown import with its images stored, ready for the transaction.
pub(super) struct StoredImport {
    pub(super) content_json: String,
    pub(super) fields: analyse::DraftFields,
    /// (session path, stored file, check) of each image.
    images: Vec<(String, Stored, media::Checked)>,
    missing: u32,
    external: u32,
}

impl StoredImport {
    /// Distinct files stored (two paths may hold the same bytes).
    fn distinct_files(&self) -> u32 {
        let files: std::collections::HashSet<&str> = self
            .images
            .iter()
            .map(|(_, f, _)| f.path.as_str())
            .collect();
        u32::try_from(files.len()).unwrap_or(u32::MAX)
    }
}

async fn confirm_markdown(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    dir: &Path,
    meta: &Meta,
    locale: Locale,
) -> Result<(Created, SemaphorePermit<'static>), ServiceError> {
    let label = translate(locale, "import.missing_placeholder")
        .unwrap_or("Missing image: {path}")
        .to_string();
    let (work_dir, work_meta) = (dir.to_path_buf(), meta.clone());
    let media_dir = parts.media_dir.clone();
    let (tz, now) = (parts.site_tz.clone(), jiff::Timestamp::now());
    // Paths of the media files this confirm created: removed on failure.
    let (result, permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let mut created = Vec::new();
        let result = store_images(
            &work_dir,
            &work_meta,
            &media_dir,
            &label,
            &tz,
            now,
            &mut created,
        );
        (
            result
                .map_err(|e| (e, created.clone()))
                .map(|s| (s, created)),
            permit,
        )
    })
    .await
    .map_err(internal)?;
    let (stored, mut created) = match result {
        Ok(ok) => ok,
        Err((err, created)) => {
            media::remove_unused_files(parts.db, &parts.media_dir, created).await;
            return Err(err);
        }
    };
    let written = write_markdown_post(parts, actor, dir, meta, &stored, &mut created).await;
    match written {
        Ok(post_id) => {
            let created = Created {
                post_id,
                target: meta.target,
                kind: Kind::Markdown,
                images_stored: stored.distinct_files(),
                images_missing: stored.missing,
                images_external: stored.external,
            };
            Ok((created, permit))
        }
        Err(err) => {
            media::remove_unused_files(parts.db, &parts.media_dir, created).await;
            Err(err)
        }
    }
}

/// Resolve and check the entry's images, store each in the media store
/// (`created` gets the files that did not exist), and convert the entry
/// with their URLs.
fn store_images(
    dir: &Path,
    meta: &Meta,
    media_dir: &Path,
    label: &str,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
    created: &mut Vec<String>,
) -> Result<StoredImport, ServiceError> {
    let entry = meta
        .entry
        .clone()
        .ok_or_else(|| anyhow::anyhow!("import session without an entry"))?;
    let unpacked = meta
        .unpacked
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Markdown import session not unpacked"))?;
    let prepared = images::prepare(dir, &unpacked.files, &entry, meta.target)?;
    let files_dir = dir.join(FILES);
    let mut urls = HashMap::new();
    let mut images = Vec::new();
    for image in &prepared.images {
        // One image at a time under the image work slot: the media job
        // gets a turn between them.
        let _work = staging::image_work_permit_blocking()?;
        let stored = media::store_file(
            media_dir,
            &files_dir.join(&image.path),
            image.checked.format,
        )?;
        if stored.created_file {
            created.push(stored.path.clone());
        }
        urls.insert(image.path.clone(), media::media_url(&stored.path));
        images.push((image.path.clone(), stored, image.checked));
    }
    let converted = images::convert_with(&prepared, &urls, &|r: &str| label.replace("{path}", r))?;
    let rows = prepared.rows();
    let count = |f: &dyn Fn(Outcome) -> bool| {
        u32::try_from(rows.iter().filter(|r| f(r.outcome)).count()).unwrap_or(u32::MAX)
    };
    let content_json = serde_json::to_string(&converted.doc).map_err(anyhow::Error::from)?;
    Ok(StoredImport {
        content_json,
        fields: analyse::draft_fields(&converted, &meta.name, tz, now),
        images,
        missing: count(&|o| o.boxed()),
        external: count(&|o| o == Outcome::External),
    })
}

/// The one write transaction of a Markdown confirm: media rows, a check
/// that every media file is still on disk (a purge may have removed a file
/// that already existed; it is copied again), the post (or the About page's
/// new content), its media references and the audit row.
async fn write_markdown_post(
    parts: &ImportParts<'_>,
    actor: &User,
    dir: &Path,
    meta: &Meta,
    stored: &StoredImport,
    created: &mut Vec<String>,
) -> Result<i64, ServiceError> {
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    for (path, file, checked) in &stored.images {
        media::upsert(&mut tx, file, checked, path, actor).await?;
    }
    confirm_hook(&parts.media_dir);
    let (media_dir, files_dir) = (parts.media_dir.clone(), dir.join(FILES));
    let images = stored.images.clone();
    let recopied = blocking(move || -> Result<Vec<String>, ServiceError> {
        let mut again = Vec::new();
        for (path, file, checked) in &images {
            if media_dir.join(&file.path).symlink_metadata().is_err() {
                // Waits for the image work slot inside the write
                // transaction: rare (a purge removed a file that already
                // existed), and the media job never holds the slot across a
                // database call, so the wait is one image's work at most.
                let _work = staging::image_work_permit_blocking()?;
                let copy = media::store_file(&media_dir, &files_dir.join(path), checked.format)?;
                if copy.created_file {
                    again.push(copy.path);
                }
            }
        }
        Ok(again)
    })
    .await?;
    created.extend(recopied?);

    let (post_id, action) = put_content(&mut tx, actor, meta, stored).await?;
    let images_stored = stored.distinct_files();
    posts::audit(
        &mut tx,
        Some(actor.id),
        action,
        post_id,
        json!({
            "kind": "text",
            "import": import_detail(meta, images_stored, stored.missing, stored.external),
        }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(post_id)
}

#[cfg(test)]
static CONFIRM_HOOK: std::sync::Mutex<Option<ConfirmHook>> = std::sync::Mutex::new(None);

/// Test seam: run `hook` inside the confirm transaction, after the media
/// rows, for confirms into `media_dir` only, until the guard is dropped.
#[cfg(test)]
async fn set_confirm_hook(media_dir: &Path, hook: ConfirmHook) -> HookGuard {
    let store = |hook| *CONFIRM_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    HookGuard::set(store, media_dir, hook).await
}

/// Does nothing outside unit tests.
fn confirm_hook(_media_dir: &Path) {
    #[cfg(test)]
    {
        let hook = CONFIRM_HOOK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(_media_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use super::super::testing::{parts_of, setup};
    use super::super::{
        ReportState, UploadFile, add_files, added_upload_path, new_session, report, start,
    };

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    /// A Markdown session using one image, `a.png` (added after the upload).
    async fn session_with_image(parts: &ImportParts<'_>, actor: &User) -> String {
        let permit = staging::upload_permit().await;
        let (session, permit) = new_session(parts, actor, permit).await.unwrap();
        let path = session.upload_path("p.md").unwrap();
        std::fs::write(&path, b"![](a.png)\n").unwrap();
        let id = start(
            parts,
            actor,
            permit,
            session,
            UploadFile {
                name: "p.md".into(),
                path,
                size: 11,
                sha256: String::new(),
            },
            Vec::new(),
            super::super::Target::Post,
        )
        .await
        .unwrap();
        let added = added_upload_path(parts, actor, &id, "a.png").await.unwrap();
        std::fs::write(&added, png(3, 3)).unwrap();
        add_files(
            parts,
            actor,
            staging::upload_permit().await,
            &id,
            UploadFile {
                name: "a.png".into(),
                path: added,
                size: 0,
                sha256: String::new(),
            },
        )
        .await
        .unwrap();
        id
    }

    /// Every media file on disk, as `aa/<file>`.
    fn media_files(media_dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for dir in std::fs::read_dir(media_dir).into_iter().flatten().flatten() {
            let name = dir.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            for file in std::fs::read_dir(dir.path()).unwrap().flatten() {
                out.push(format!("{name}/{}", file.file_name().to_string_lossy()));
            }
        }
        out.sort();
        out
    }

    /// A media file that disappears between its store and the commit (a
    /// purge of the last post using the same bytes) is copied again, so
    /// the new post never points at a missing file.
    #[tokio::test]
    async fn confirm_copies_a_media_file_removed_before_the_commit() {
        let root = tempfile::tempdir().unwrap();
        let (db, actor) = setup(root.path()).await;
        let parts = parts_of(&db, root.path());
        let id = session_with_image(&parts, &actor).await;

        let hook = set_confirm_hook(
            &parts.media_dir,
            Arc::new(|media_dir: &Path| {
                for path in media_files(media_dir) {
                    std::fs::remove_file(media_dir.join(path)).unwrap();
                }
            }),
        )
        .await;
        let created = confirm(
            &parts,
            &actor,
            staging::upload_permit().await,
            &id,
            Locale::En,
        )
        .await;
        drop(hook);
        let created = created.unwrap();
        assert_eq!(created.images_stored, 1);
        let path: String = sqlx::query_scalar("SELECT path FROM media")
            .fetch_one(&db.read)
            .await
            .unwrap();
        assert!(
            parts.media_dir.join(&path).is_file(),
            "{path} was not copied again"
        );
    }

    /// A client that goes away during a confirm does not stop it: the
    /// draft is created, the session marked, the slot kept to the end,
    /// and no media file is left without its row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_confirm_still_finishes() {
        use std::sync::{Mutex, mpsc};

        let root = tempfile::tempdir().unwrap();
        let (db, actor) = setup(root.path()).await;
        let id = session_with_image(&parts_of(&db, root.path()), &actor).await;

        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, release_rx) = (Mutex::new(started_tx), Mutex::new(release_rx));
        let media_dir = parts_of(&db, root.path()).media_dir;
        let hook = set_confirm_hook(
            &media_dir,
            Arc::new(move |_: &Path| {
                started_tx.lock().unwrap().send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }),
        )
        .await;
        let request = tokio::spawn({
            let (db, actor, id) = (db.clone(), actor.clone(), id.clone());
            let root = root.path().to_path_buf();
            async move {
                let permit = staging::upload_permit().await;
                confirm(&parts_of(&db, &root), &actor, permit, &id, Locale::En).await
            }
        });
        // A confirm refused before the hook would never send: fail, not hang.
        tokio::task::spawn_blocking(move || {
            started_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the confirm never reached its hook (refused early?)")
        })
        .await
        .unwrap();
        request.abort();
        release_tx.send(()).unwrap();
        let _ = request.await;
        // The slot comes back once the confirm has ended.
        let permit =
            tokio::time::timeout(std::time::Duration::from_secs(10), staging::upload_permit())
                .await;
        drop(hook);
        drop(permit.expect("the confirm never released the slot"));

        let parts = parts_of(&db, root.path());
        let created = match report(&parts, &actor, &id).await.unwrap() {
            ReportState::Confirmed(created) => created,
            ReportState::Open(_) => panic!("the dropped confirm left the session open"),
        };
        crate::services::posts::get(&db, &actor, created.post_id)
            .await
            .unwrap();
        let rows: Vec<String> = sqlx::query_scalar("SELECT path FROM media ORDER BY path")
            .fetch_all(&db.read)
            .await
            .unwrap();
        assert_eq!(media_files(&parts.media_dir), rows);
        assert_eq!(rows.len(), 1);
    }
}
