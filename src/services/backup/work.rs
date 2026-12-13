//! What every run shares (a backup, the restore check, an export): taking
//! the turn and ending an unfinished run row, panics, the working folder,
//! file work off the async workers, sealing, packs, disk room and the
//! passphrase.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};

use super::BackupError;
use super::crypt;
use super::manifest::WalkedFile;
use super::pack::PackBuilder;
use crate::db::Db;
use crate::repo;
use crate::repo::backups::RunCounts;
use crate::services::users::User;

/// Free disk a run needs beyond the size of the database.
pub const DISK_MARGIN: u64 = 256 * 1024 * 1024;

/// Insert the `running` row unless a backup or a cleanup run is going. One
/// transaction on the single write connection, so a cleanup start cannot
/// slip in between the check and the insert.
pub(super) async fn take_turn(
    db: &Db,
    kind: &str,
    destination: &str,
    actor: Option<&User>,
) -> Result<i64, BackupError> {
    let mut tx = db.write.begin().await.map_err(internal)?;
    if repo::cleanup::running(&mut *tx)
        .await
        .map_err(internal)?
        .is_some()
    {
        return Err(BackupError::Busy);
    }
    let id = repo::backups::insert_run(&mut *tx, kind, destination, actor.map(|u| u.id))
        .await
        .map_err(internal)?
        .ok_or(BackupError::Busy)?;
    tx.commit().await.map_err(internal)?;
    Ok(id)
}

/// Armed while a run row is `running`. Dropped armed (the run future was
/// cancelled, or ending the row failed), it ends the row with `status` and
/// `error` (a backup: `interrupted`) and empties the working folder in the
/// background, so the next backup or cleanup is not refused until a
/// restart.
pub(super) struct Unfinished {
    pub db: Db,
    pub run_id: i64,
    pub work: PathBuf,
    pub armed: bool,
    pub status: &'static str,
    pub error: Option<&'static str>,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (db, run_id, work) = (self.db.clone(), self.run_id, self.work.clone());
        let (status, error) = (self.status, self.error);
        handle.spawn(async move {
            if let Err(err) = tokio::task::spawn_blocking(move || remove_work(&work)).await {
                tracing::warn!(%err, "cannot empty the backup working folder");
            }
            if let Err(err) = repo::backups::finish_run(
                &db.write,
                run_id,
                status,
                &RunCounts::default(),
                None,
                error,
            )
            .await
            {
                tracing::error!(run_id, error = %format!("{err:#}"), "cannot end a stopped backup run");
            }
        });
    }
}

/// A database or task failure inside a run: logged in full, stored as `io`.
pub(super) fn internal(err: impl std::fmt::Display) -> BackupError {
    tracing::error!(error = %err, "backup run: internal error");
    BackupError::Io(err.to_string())
}

/// Run `fut`; `None` when it panicked (the backup job runs each look
/// through it, so a panic does not end the job).
pub async fn catch_panic<'a, T>(
    fut: impl std::future::Future<Output = T> + Send + 'a,
) -> Option<T> {
    CatchUnwind(Box::pin(fut)).await.ok()
}

/// Polls a future and turns a panic inside it into an `Err`.
pub(super) struct CatchUnwind<'a, T>(pub(super) Pin<Box<dyn Future<Output = T> + Send + 'a>>);

impl<T> Future for CatchUnwind<'_, T> {
    type Output = std::thread::Result<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = &mut self.get_mut().0;
        match std::panic::catch_unwind(AssertUnwindSafe(|| inner.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    }
}

/// Remove the working folder; one already gone is fine.
pub(super) fn remove_work(work: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(work) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Run a remote call off the async workers where the runtime allows it
/// (the server's multi-thread runtime); inline otherwise (unit tests).
pub(super) fn blocking<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// File work on the blocking pool.
pub(super) async fn file_work<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, BackupError> + Send + 'static,
) -> Result<T, BackupError> {
    tokio::task::spawn_blocking(f).await.map_err(internal)?
}

/// `src` sealed (gzip if asked, age when a passphrase is set) into `dst`.
pub(super) async fn seal(
    src: PathBuf,
    dst: PathBuf,
    gzip: bool,
    passphrase: Option<String>,
) -> Result<(), BackupError> {
    file_work(move || {
        crypt::seal_file(&src, &dst, gzip, passphrase.as_deref())?;
        // The plain copy is sealed; a leftover goes when the working folder is emptied.
        let _ = std::fs::remove_file(&src);
        Ok(())
    })
    .await
}

/// One pack built from the head of `todo`: the files it holds, the files
/// dropped (gone or changing while read), and the files left for the next
/// pack.
pub(super) struct Built {
    pub added: Vec<WalkedFile>,
    pub dropped: usize,
    pub rest: Vec<WalkedFile>,
}

/// Fills a pack up to `limit` bytes of files (the last file may pass it).
pub(super) fn build_pack(
    data_dir: &Path,
    work: &Path,
    dst: &Path,
    mut todo: Vec<WalkedFile>,
    limit: u64,
) -> Result<Built, BackupError> {
    let mut builder = PackBuilder::new(data_dir, work)?;
    let mut added = Vec::new();
    let mut dropped = 0;
    let mut taken = 0;
    for file in &todo {
        if builder.size() >= limit {
            break;
        }
        taken += 1;
        if builder.add_walked(&file.path, file.size)? {
            added.push(file.clone());
        } else {
            dropped += 1;
        }
    }
    let rest = todo.split_off(taken);
    if added.is_empty() {
        drop(builder);
    } else {
        builder.finish(dst)?;
    }
    Ok(Built {
        added,
        dropped,
        rest,
    })
}

/// The bytes of files the next pack takes from the head of `todo`, the way
/// [`build_pack`] picks them: files until `limit` is reached, the last one
/// whole (zip headers are small next to [`DISK_MARGIN`]).
pub(super) fn pack_bytes(todo: &[WalkedFile], limit: u64) -> u64 {
    let mut total: u64 = 0;
    for file in todo {
        if total >= limit {
            break;
        }
        total = total.saturating_add(file.size);
    }
    total
}

/// Free bytes on the data disk (a test may set them).
/// [`BackupError::DiskFull`] unless the data disk has `bytes` free and
/// [`DISK_MARGIN`] more, so a run never fills the disk the blog writes to.
pub(super) fn need_room(data_dir: &Path, bytes: u64) -> Result<(), BackupError> {
    if free_bytes(data_dir)? < bytes.saturating_add(DISK_MARGIN) {
        return Err(BackupError::DiskFull);
    }
    Ok(())
}

pub(super) fn free_bytes(data_dir: &Path) -> Result<u64, BackupError> {
    #[cfg(test)]
    if let Some(free) = super::test_support::FAKE_FREE.with(std::cell::Cell::get) {
        return Ok(free);
    }
    Ok(crate::services::storage::disk_usage(data_dir)?.free)
}

/// `BACKUP_PASSPHRASE` as text; `Err(Passphrase)` when it is not UTF-8.
pub(super) fn passphrase(cfg: &crate::config::Config) -> Result<Option<String>, BackupError> {
    match &cfg.backup.passphrase {
        Some(secret) => Ok(Some(
            std::str::from_utf8(secret.expose())
                .map_err(|_| BackupError::Passphrase)?
                .to_string(),
        )),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_bytes_follows_the_pack_limit() {
        let file = |size| WalkedFile {
            path: "media/a.png".into(),
            size,
            mtime_ns: 0,
        };
        assert_eq!(pack_bytes(&[], 10), 0);
        assert_eq!(pack_bytes(&[file(4), file(4), file(4)], 10), 12);
        assert_eq!(pack_bytes(&[file(4), file(7), file(4)], 10), 11);
        assert_eq!(pack_bytes(&[file(30), file(4)], 10), 30);
    }
}
