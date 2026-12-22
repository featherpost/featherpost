//! Creating an HTML post or adding a version: the upload staged on a
//! blocking thread that holds the upload slot, then the rows written.

use std::path::{Path, PathBuf};

use anyhow::Context;
use bytes::Bytes;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;
use tokio::sync::SemaphorePermit;

use crate::repo;
use crate::repo::html_posts::NewVersion;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::posts::{self, MAX_TITLE_CHARS, Post};
use crate::services::search::fold_d;
use crate::services::users::User;
use crate::services::{ServiceError, staging};

use super::bundle::{base_name, unpack, unpack_file};
use super::edit::{editable, editable_html_post};
use super::text::{after_title, excerpt, word_count};
use super::{EXCERPT_CHARS, HtmlParts, internal, post_dir, version_dir};

/// A bundle written to a temporary folder in `pages/`, ready to be moved.
pub(super) struct Staged {
    pub(super) tmp: PathBuf,
    entry: String,
    size_bytes: u64,
    file_count: u64,
    pub(super) sha256: String,
    skipped: Vec<String>,
    pub(super) title: Option<String>,
    pub(super) text: String,
    word_count: i64,
    excerpt: String,
}

/// Where an upload's bytes are.
pub(super) enum Source {
    /// In memory (tests and callers holding the bytes).
    Bytes(Bytes),
    /// In a file (an upload streamed to disk, or an import session's).
    File(PathBuf),
}

/// Check the upload and write its files to `pages/.tmp-<random>/`, off
/// the async threads. Nothing is left on disk when the check fails.
///
/// `permit` (the heavy upload slot) moves into the blocking work and comes
/// back with its result: when the caller's future is dropped mid-way (the
/// client went away), the slot stays taken until the unpacking ends.
pub(super) async fn stage(
    pages_dir: &Path,
    upload_name: &str,
    source: Source,
    entry: Option<&str>,
    permit: SemaphorePermit<'static>,
) -> Result<(Staged, SemaphorePermit<'static>), ServiceError> {
    let (pages_dir, name) = (pages_dir.to_path_buf(), upload_name.to_string());
    let entry = entry.map(str::to_string);
    let (staged, permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let staged = stage_blocking(&pages_dir, &name, &source, entry.as_deref());
        (staged, permit)
    })
    .await
    .map_err(internal)?;
    Ok((staged?, permit))
}

fn stage_blocking(
    pages_dir: &Path,
    name: &str,
    source: &Source,
    entry: Option<&str>,
) -> Result<Staged, ServiceError> {
    let tmp = staging::temp_dir_in(pages_dir);
    let (bundle, sha256) = match source {
        Source::Bytes(bytes) => (
            unpack(name, bytes, &tmp, entry)?,
            hex(&Sha256::digest(bytes)),
        ),
        Source::File(path) => {
            let bundle = unpack_file(name, path, &tmp, entry)?;
            match file_sha256(path) {
                Ok(sha256) => (bundle, sha256),
                Err(err) => {
                    staging::remove_dir(&tmp);
                    return Err(err.into());
                }
            }
        }
    };
    let excerpt = excerpt(
        after_title(&bundle.text, bundle.title.as_deref()),
        EXCERPT_CHARS,
    );
    Ok(Staged {
        tmp,
        entry: bundle.entry,
        size_bytes: bundle.size_bytes,
        file_count: bundle.files.len() as u64,
        sha256,
        skipped: bundle.skipped,
        title: bundle.title,
        word_count: word_count(&bundle.text),
        excerpt,
        text: bundle.text,
    })
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of a file's bytes (lowercase hex), read in chunks.
fn file_sha256(path: &Path) -> anyhow::Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf)
            .with_context(|| format!("cannot read {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// A version recorded by [`add_staged`].
pub(super) struct AddedVersion {
    /// `html_page_versions.id`.
    pub(super) id: i64,
    pub(super) version: i64,
    /// The folder its files were moved to.
    pub(super) dir: PathBuf,
}

/// Record the staged files as the next version of `post` and make it
/// current, moving the files into place, inside `tx` (not committed).
pub(super) async fn add_staged(
    tx: &mut SqliteConnection,
    pages_dir: &Path,
    actor: &User,
    post_id: i64,
    staged: &Staged,
) -> Result<AddedVersion, ServiceError> {
    let version = repo::html_posts::next_version(&mut *tx, post_id).await?;
    let skipped = serde_json::to_string(&staged.skipped).map_err(anyhow::Error::from)?;
    let version_id = repo::html_posts::insert(
        &mut *tx,
        &NewVersion {
            post_id,
            version,
            entry_file: &staged.entry,
            file_count: i64::try_from(staged.file_count).unwrap_or(i64::MAX),
            size_bytes: i64::try_from(staged.size_bytes).unwrap_or(i64::MAX),
            sha256: &staged.sha256,
            skipped: &skipped,
            word_count: staged.word_count,
            excerpt: &staged.excerpt,
            created_by: Some(actor.id),
        },
    )
    .await?;
    repo::posts::set_current_html_version(&mut *tx, post_id, version_id).await?;
    // The row did not exist, so a folder already there is left over from an
    // interrupted upload: it is replaced.
    let target = version_dir(pages_dir, post_id, version);
    let (tmp, to) = (staged.tmp.clone(), target.clone());
    tokio::task::spawn_blocking(move || staging::move_into_place(&tmp, &to))
        .await
        .map_err(internal)??;
    Ok(AddedVersion {
        id: version_id,
        version,
        dir: target,
    })
}

/// Commit `tx`; on failure the files moved to `written` are removed.
pub(super) async fn commit(
    tx: sqlx::Transaction<'_, sqlx::Sqlite>,
    written: &Path,
) -> Result<(), ServiceError> {
    if let Err(err) = tx.commit().await {
        staging::remove_dir(written);
        return Err(anyhow::Error::from(err).into());
    }
    Ok(())
}

/// Put the post into the search index with the text of its live page.
pub(super) async fn index(
    tx: &mut SqliteConnection,
    post: &Post,
    text: &str,
) -> Result<(), ServiceError> {
    repo::posts::index(
        &mut *tx,
        post.id,
        &fold_d(&post.title),
        &fold_d(&post.summary),
        &fold_d(text),
    )
    .await?;
    Ok(())
}

/// The default title of an upload without a `<title>`: its file name
/// without the extension, at most 200 characters.
pub(super) fn title_from_name(upload_name: &str) -> String {
    let name = base_name(upload_name);
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    stem.trim().chars().take(MAX_TITLE_CHARS).collect()
}

/// Create a draft HTML post from an upload, with the upload as version 1.
/// The title is the page's `<title>`, else the file name; the slug comes
/// from the title like a text post's. Returns the post ID.
///
/// `permit` is the heavy upload slot ([`staging::upload_permit`]), held
/// until the post is stored and moved into the unpacking work.
pub async fn create(
    parts: &HtmlParts<'_>,
    actor: &User,
    upload_name: &str,
    bytes: Bytes,
    permit: SemaphorePermit<'static>,
) -> Result<i64, ServiceError> {
    create_from(
        parts,
        actor,
        upload_name,
        Source::Bytes(bytes),
        None,
        None,
        permit,
    )
    .await
    .map(|(id, _permit)| id)
}

/// [`create`] from an upload stored in the file at `path` (an import
/// session's), with the entry page `entry` when given (any stored
/// `.html`/`.htm` of the bundle; else the automatic rule). `import`, when
/// given, is added to the `post.created` audit detail under `import`.
/// The upload slot `permit` comes back with the post ID, so the caller
/// can hold it until its own bookkeeping is done.
pub async fn create_from_path(
    parts: &HtmlParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    upload_name: &str,
    path: &Path,
    entry: Option<&str>,
    import: Option<serde_json::Value>,
) -> Result<(i64, SemaphorePermit<'static>), ServiceError> {
    create_from(
        parts,
        actor,
        upload_name,
        Source::File(path.to_path_buf()),
        entry,
        import,
        permit,
    )
    .await
}

async fn create_from(
    parts: &HtmlParts<'_>,
    actor: &User,
    upload_name: &str,
    source: Source,
    entry: Option<&str>,
    import: Option<serde_json::Value>,
    permit: SemaphorePermit<'static>,
) -> Result<(i64, SemaphorePermit<'static>), ServiceError> {
    // Refused before anything is unpacked.
    access::require(actor, Perm::HtmlPostUpload)?;
    let (staged, permit) = stage(&parts.pages_dir, upload_name, source, entry, permit).await?;
    let result = create_staged(parts, actor, upload_name, &staged, import).await;
    if result.is_err() {
        staging::remove_dir(&staged.tmp);
    }
    result.map(|id| (id, permit))
}

async fn create_staged(
    parts: &HtmlParts<'_>,
    actor: &User,
    upload_name: &str,
    staged: &Staged,
    import: Option<serde_json::Value>,
) -> Result<i64, ServiceError> {
    let title = staged
        .title
        .clone()
        .unwrap_or_else(|| title_from_name(upload_name));
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let id = repo::posts::insert_html(&mut *tx, actor.id).await?;
    let slug = posts::derive_slug(&mut tx, &title, id).await?;
    repo::posts::set_meta(&mut *tx, id, &title, "", slug.as_deref()).await?;
    let post = editable_html_post(&mut tx, actor, id).await?;
    index(&mut tx, &post, &staged.text).await?;
    let AddedVersion { version, .. } =
        add_staged(&mut tx, &parts.pages_dir, actor, id, staged).await?;
    // From here a failure leaves no post, so its whole folder goes.
    let dir = post_dir(&parts.pages_dir, id);
    let mut detail = json!({ "kind": "html", "version": version, "sha256": staged.sha256 });
    if let Some(import) = import {
        detail["import"] = import;
    }
    let audit = posts::audit(&mut tx, Some(actor.id), "post.created", id, detail).await;
    if let Err(err) = audit {
        staging::remove_dir(&dir);
        return Err(err);
    }
    commit(tx, &dir).await?;
    Ok(id)
}

/// Add an upload as the next version of an HTML post and make it current.
/// The post's title, slug and summary stay; its search text is the new
/// page's. A trashed post is `Conflict("in_trash")`. `permit` is the heavy
/// upload slot, as for [`create`].
pub async fn add_version(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    upload_name: &str,
    bytes: Bytes,
    permit: SemaphorePermit<'static>,
) -> Result<(), ServiceError> {
    let source = Source::Bytes(bytes);
    add_version_from(parts, actor, post_id, upload_name, source, permit).await
}

/// [`add_version`] from an upload stored in the file at `path` (the upload
/// routes stream it there, so a 100 MiB bundle is never held in memory).
pub async fn add_version_from_path(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    upload_name: &str,
    path: &Path,
    permit: SemaphorePermit<'static>,
) -> Result<(), ServiceError> {
    let source = Source::File(path.to_path_buf());
    add_version_from(parts, actor, post_id, upload_name, source, permit).await
}

async fn add_version_from(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    upload_name: &str,
    source: Source,
    permit: SemaphorePermit<'static>,
) -> Result<(), ServiceError> {
    // Checked first so a refused post costs no unpacking; checked again
    // inside the transaction.
    access::require(actor, Perm::HtmlPostUpload)?;
    editable(actor, repo::posts::find(&parts.db.read, post_id).await?)?;
    let (staged, _permit) = stage(&parts.pages_dir, upload_name, source, None, permit).await?;
    let result = add_version_staged(parts, actor, post_id, &staged).await;
    if result.is_err() {
        staging::remove_dir(&staged.tmp);
    }
    result?;
    parts.pages.clear_pages();
    Ok(())
}

async fn add_version_staged(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    staged: &Staged,
) -> Result<(), ServiceError> {
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    access::require(actor, Perm::HtmlPostUpload)?;
    let post = editable_html_post(&mut tx, actor, post_id).await?;
    index(&mut tx, &post, &staged.text).await?;
    let AddedVersion {
        version,
        dir: target,
        ..
    } = add_staged(&mut tx, &parts.pages_dir, actor, post_id, staged).await?;
    let audit = posts::audit(
        &mut tx,
        Some(actor.id),
        "post.html_version_added",
        post_id,
        json!({ "version": version, "sha256": staged.sha256 }),
    )
    .await;
    if let Err(err) = audit {
        staging::remove_dir(&target);
        return Err(err);
    }
    commit(tx, &target).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::ClearPages;

    struct NoPages;

    impl ClearPages for NoPages {
        fn clear_pages(&self) {}
    }

    /// The upload slot is the blocking work's: dropping the request future
    /// (a client that disconnects) while the bundle is being unpacked does
    /// not free it; it is free again once the unpacking ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_upload_slot_is_held_until_the_blocking_work_ends() {
        use std::sync::{Arc, Mutex, mpsc};

        let root = tempfile::tempdir().unwrap();
        let db = crate::db::open(&root.path().join("db.sqlite"), &root.path().join("backups"))
            .await
            .unwrap();
        let pages_dir = root.path().join("pages");
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, release_rx) = (Mutex::new(started_tx), Mutex::new(release_rx));
        // The hook is process-wide and only runs under the slot. It is set
        // and cleared while this test owns the slot, so it never runs in
        // another test's upload.
        let permit = staging::upload_permit().await;
        let hook = staging::set_blocking_hook(Arc::new(move || {
            started_tx.lock().unwrap().send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }));

        let request = tokio::spawn({
            let pages_dir = pages_dir.clone();
            async move {
                let parts = HtmlParts {
                    db: &db,
                    pages_dir,
                    pages: &NoPages,
                };
                let actor = User {
                    id: 1,
                    username: "admin".into(),
                    display_name: "Admin".into(),
                    password_hash: None,
                    role: "admin".into(),
                    locale: None,
                    color_mode: "system".into(),
                    disabled_at: None,
                    last_login_at: None,
                };
                create(
                    &parts,
                    &actor,
                    "p.html",
                    Bytes::from_static(b"<p>x</p>"),
                    permit,
                )
                .await
            }
        });
        // The blocking work has started; now the client goes away. A
        // refusal before the hook would never send: fail rather than hang.
        tokio::task::spawn_blocking(move || {
            started_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the upload never reached its blocking work (refused early?)")
        })
        .await
        .unwrap();
        drop(hook);
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());

        // The request future is gone, the unpacking still runs: no slot.
        assert!(staging::try_upload_permit().is_none());
        release_tx.send(()).unwrap();
        // It ends, and the slot comes back.
        let back =
            tokio::time::timeout(std::time::Duration::from_secs(10), staging::upload_permit())
                .await;
        assert!(back.is_ok(), "the slot was not freed after the work ended");
    }

    #[test]
    fn default_titles_come_from_the_file_name() {
        assert_eq!(title_from_name("My Page.html"), "My Page");
        assert_eq!(title_from_name("x/y/site.v2.zip"), "site.v2");
        assert_eq!(title_from_name(".zip"), ".zip");
    }
}
