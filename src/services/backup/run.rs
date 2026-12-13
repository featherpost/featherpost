//! One backup run (spec "The run", steps 1 to 9): the turn with cleanup,
//! the chain, the skip test, the snapshot, the packs, the upload, the
//! bookkeeping and retention.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};

use jiff::Timestamp;

use super::manifest::{self, FileEntry, Manifest, ObjRef, WalkedFile};
use super::pack::{PACK_LIMIT, PackBuilder};
use super::{BackupError, BackupParts, Destination, LAST_SUCCESS_AT_KEY, crypt, retention};
use crate::db::Db;
use crate::repo;
use crate::repo::backups::{NewObject, RunCounts, SentFile};
use crate::services::remote::Remote;
use crate::services::users::User;

/// Who started a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    Scheduled,
    Manual,
    /// A full copy built for download; never sent to a destination.
    Export,
}

impl RunKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::Export => "export",
        }
    }
}

/// How a run ended. A run that could not start (another run or a cleanup
/// holds the turn, no destination) is an `Err` of [`run`] instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    Success { run_id: i64, stamp: String },
    Skipped { run_id: i64 },
    Failed { run_id: i64, code: &'static str },
}

/// Free disk a run needs beyond the size of the database.
pub const DISK_MARGIN: u64 = 256 * 1024 * 1024;

/// Change counter at the last good run.
pub const LAST_SEQ_KEY: &str = "backup_last_seq";
/// `<destination>:<place>:<key_id>:<stamp of the chain's first run>`; see
/// [`place_prefix`].
pub const CHAIN_KEY: &str = "backup_chain";
pub const KEY_ID_KEY: &str = "backup_key_id";
pub const LAST_GOOD_AT_KEY: &str = "backup_last_good_at";
pub const STALE_NOTIFIED_KEY: &str = "backup_stale_notified";

/// `<destination>:<place>:`, the start of every chain whose objects are
/// where `remote` puts them; `<place>` is a short hash of
/// [`Remote::place`].
pub(super) fn place_prefix(destination: Destination, remote: &dyn Remote) -> String {
    format!(
        "{}:{}:",
        destination.code(),
        crypt::short_hash(&remote.place())
    )
}

/// Count a change the content triggers cannot see, such as files removed
/// without a row change (the skip test then backs up).
pub async fn note_change(db: &Db) -> anyhow::Result<()> {
    repo::backups::bump_content(&db.write).await
}

/// Run a backup to the active destination through `remote`.
///
/// `Err(Busy)` when another backup or a cleanup run holds the turn and
/// `Err(NotConfigured)` without a destination; both leave no run row. Every
/// other failure, a panic included, ends the run row as `failed` and is
/// `Ok(Failed)`.
///
/// Callers run it in its own task (`tokio::spawn`), not from a request
/// that can be cancelled. If the future is dropped anyway, the row becomes
/// `interrupted` and the working folder is emptied in the background.
pub async fn run(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    kind: RunKind,
    actor: Option<&User>,
    now: Timestamp,
) -> Result<RunOutcome, BackupError> {
    let destination = super::active(parts)
        .await
        .map_err(internal)?
        .ok_or(BackupError::NotConfigured)?;
    let run_id = take_turn(parts.db, kind.code(), destination.code(), actor).await?;
    let work = parts.cfg.backup_tmp_dir();
    let mut guard = Unfinished {
        db: parts.db.clone(),
        run_id,
        work: work.clone(),
        armed: true,
        status: "interrupted",
        error: None,
    };
    parts.progress.store(0, Ordering::Relaxed);

    let mut counts = RunCounts::default();
    let result = CatchUnwind(Box::pin(steps(
        parts,
        remote,
        kind,
        destination,
        run_id,
        now,
        &work,
        &mut counts,
    )))
    .await
    .unwrap_or_else(|_| {
        tracing::error!(run_id, "backup run panicked");
        Err(BackupError::Io(
            "the backup run stopped on an internal error".into(),
        ))
    });

    // Step 9: nothing stays in the working folder, whatever happened.
    let clean = work.clone();
    match tokio::task::spawn_blocking(move || remove_work(&clean)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::warn!(%err, "cannot empty the backup working folder"),
        Err(err) => tracing::warn!(%err, "cannot empty the backup working folder"),
    }

    let db = &parts.db.write;
    let outcome = match result {
        Ok(Done::Skipped) => {
            repo::backups::finish_run(db, run_id, "skipped", &counts, None, None)
                .await
                .map_err(internal)?;
            RunOutcome::Skipped { run_id }
        }
        Ok(Done::Success(stamp)) => {
            repo::backups::finish_run(db, run_id, "success", &counts, Some(&stamp), None)
                .await
                .map_err(internal)?;
            RunOutcome::Success { run_id, stamp }
        }
        Err(err) => {
            let code = err.code();
            tracing::warn!(run_id, code, error = %err, "backup run failed");
            repo::backups::finish_run(db, run_id, "failed", &counts, None, Some(code))
                .await
                .map_err(internal)?;
            RunOutcome::Failed { run_id, code }
        }
    };
    guard.armed = false;
    Ok(outcome)
}

/// Remove the working folder; one already gone is fine.
pub(super) fn remove_work(work: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(work) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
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

enum Done {
    Skipped,
    Success(String),
}

/// A database or task failure inside a run: logged in full, stored as `io`.
pub(super) fn internal(err: impl std::fmt::Display) -> BackupError {
    tracing::error!(error = %err, "backup run: internal error");
    BackupError::Io(err.to_string())
}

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

/// The first stamp at or after `now` that no object of `destination` uses:
/// names are never uploaded twice (Drive would keep both).
async fn free_stamp(
    db: &Db,
    destination: Destination,
    mut now: Timestamp,
) -> Result<String, BackupError> {
    loop {
        let stamp = manifest::stamp(now);
        if !repo::backups::stamp_taken(&db.read, destination.code(), &stamp)
            .await
            .map_err(internal)?
        {
            return Ok(stamp);
        }
        now += jiff::SignedDuration::from_secs(1);
    }
}

/// Upload one local file and record it; returns its object id.
#[allow(clippy::too_many_arguments)]
async fn upload(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    destination: Destination,
    chain: &str,
    stamp: &str,
    kind: &str,
    name: &str,
    file: &Path,
    counts: &mut RunCounts,
) -> Result<(i64, ObjRef), BackupError> {
    let path = file.to_path_buf();
    let (size, sha256) = file_work(move || Ok(crypt::sha256_file(&path)?)).await?;
    let remote_id = blocking(|| remote.put(name, file, size, &sha256))?;
    let mut conn = parts.db.write.acquire().await.map_err(internal)?;
    let id = repo::backups::insert_object(
        &mut conn,
        &NewObject {
            destination: destination.code().to_string(),
            chain: chain.to_string(),
            kind: kind.to_string(),
            name: name.to_string(),
            remote_id,
            stamp: stamp.to_string(),
            size: i64::try_from(size).unwrap_or(i64::MAX),
            sha256: sha256.clone(),
            unreadable: false,
        },
    )
    .await
    .map_err(internal)?;
    counts.bytes_sent += i64::try_from(size).unwrap_or(i64::MAX);
    parts.progress.fetch_add(size, Ordering::Relaxed);
    // Sent: a leftover goes when the working folder is emptied.
    let _ = std::fs::remove_file(file);
    Ok((
        id,
        ObjRef {
            name: name.to_string(),
            size,
            sha256,
            db_size: None,
        },
    ))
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

#[allow(clippy::too_many_arguments)]
async fn steps(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    kind: RunKind,
    destination: Destination,
    run_id: i64,
    now: Timestamp,
    work: &Path,
    counts: &mut RunCounts,
) -> Result<Done, BackupError> {
    let db = parts.db;
    let cfg = parts.cfg;

    // 1. Preconditions.
    let passphrase = passphrase(cfg)?;
    let encrypted = passphrase.is_some();
    // The snapshot's peak: the copy and its sealed file side by side (the
    // sealed one is gzipped, so at most as large). Each pack is checked
    // again before it is built, once the snapshot is on disk.
    let db_size = std::fs::metadata(&cfg.database_path)?.len();
    need_room(&cfg.data_dir, db_size.saturating_mul(2))?;

    // 2. Chain: a new one when the destination, the place there (another
    // Drive folder, S3 bucket, prefix or endpoint) or the key changed since
    // the last success.
    let key_id = crypt::key_id(passphrase.as_deref());
    let stamp = free_stamp(db, destination, now).await?;
    let stored: Option<String> = repo::settings::get(&db.read, CHAIN_KEY)
        .await
        .map_err(internal)?;
    let place = place_prefix(destination, remote);
    let prefix = format!("{place}{key_id}:");
    let (chain, new_chain) = match stored {
        Some(chain) if chain.starts_with(&prefix) => (chain, false),
        _ => (format!("{prefix}{stamp}"), true),
    };
    let sent: HashMap<String, SentFile> = if new_chain {
        HashMap::new()
    } else {
        repo::backups::sent_files(&db.read)
            .await
            .map_err(internal)?
    };

    // 3. Skip test (scheduled runs): nothing changed in the database or
    // the files since the last good run of this chain.
    let seq = repo::backups::content_seq(&db.read)
        .await
        .map_err(internal)?;
    let is_new = |f: &WalkedFile| {
        sent.get(&f.path)
            .is_none_or(|s| i64::try_from(f.size).ok() != Some(s.size) || s.mtime_ns != f.mtime_ns)
    };
    if kind == RunKind::Scheduled && !new_chain {
        let data_dir = cfg.data_dir.clone();
        let walked = file_work(move || Ok(manifest::walk(&data_dir)?)).await?;
        let last_seq: Option<i64> = repo::settings::get(&db.read, LAST_SEQ_KEY)
            .await
            .map_err(internal)?;
        let same_set = walked.len() == sent.len();
        if last_seq == Some(seq) && same_set && !walked.iter().any(is_new) {
            let mut tx = db.write.begin().await.map_err(internal)?;
            repo::settings::set(&mut *tx, LAST_GOOD_AT_KEY, &crate::db::timestamp(now))
                .await
                .map_err(internal)?;
            repo::settings::delete(&mut *tx, STALE_NOTIFIED_KEY)
                .await
                .map_err(internal)?;
            tx.commit().await.map_err(internal)?;
            return Ok(Done::Skipped);
        }
    }
    #[cfg(test)]
    if let Some(hook) = tests::BEFORE_SNAPSHOT.take() {
        hook();
    }

    // 4. Snapshot: a copy of the database without sessions and delivery
    // errors, gzipped and sealed.
    // Only one run at a time: whatever is in the working folder is left
    // over (`VACUUM INTO` refuses an existing file).
    remove_work(work)?;
    std::fs::create_dir_all(work)?;
    let raw = work.join(format!("{stamp}.db"));
    repo::backups::vacuum_into(&db.read, &raw)
        .await
        .map_err(internal)?;
    let rows = repo::backups::strip_snapshot(&raw)
        .await
        .map_err(internal)?;
    if rows != ["ok"] {
        return Err(BackupError::Integrity(format!(
            "the database copy: {}",
            rows.join("; ")
        )));
    }
    let snapshot_db_size = std::fs::metadata(&raw)?.len();
    let snapshot_file = work.join(format!("{stamp}.db.gz.sealed"));
    seal(raw, snapshot_file.clone(), true, passphrase.clone()).await?;

    // The files are listed after the snapshot: a file is written before the
    // row that points to it is committed, so every file a row of the
    // snapshot points to is in this listing. Files added since are harmless
    // extras.
    let data_dir = cfg.data_dir.clone();
    let walked = file_work(move || Ok(manifest::walk(&data_dir)?)).await?;
    #[cfg(test)]
    if let Some(hook) = tests::AFTER_WALK.take() {
        hook();
    }
    let new_files: Vec<WalkedFile> = walked.iter().filter(|f| is_new(f)).cloned().collect();

    // 5 and 6. New files into packs, each uploaded before the next is built.
    let mut new_packs: Vec<(i64, ObjRef)> = Vec::new();
    let mut sent_now: Vec<(WalkedFile, usize)> = Vec::new();
    let mut todo = new_files;
    let mut n = 0u32;
    while !todo.is_empty() {
        n += 1;
        let zip = work.join(format!("pack-{n}.zip"));
        // The zip, plus its sealed copy until the zip is removed.
        let pack = pack_bytes(&todo, PACK_LIMIT);
        need_room(
            &cfg.data_dir,
            if encrypted {
                pack.saturating_mul(2)
            } else {
                pack
            },
        )?;
        let (data_dir, work_dir, dst) = (cfg.data_dir.clone(), work.to_path_buf(), zip.clone());
        let built =
            file_work(move || build_pack(&data_dir, &work_dir, &dst, todo, PACK_LIMIT)).await?;
        todo = built.rest;
        if built.dropped > 0 {
            counts.files_dropped += i64::try_from(built.dropped).unwrap_or(i64::MAX);
            tracing::info!(
                run_id,
                files = built.dropped,
                "files changed or vanished while read; the next run sends them"
            );
        }
        if built.added.is_empty() {
            continue;
        }
        let file = if encrypted {
            let sealed = work.join(format!("pack-{n}.zip.sealed"));
            seal(zip, sealed.clone(), false, passphrase.clone()).await?;
            sealed
        } else {
            zip
        };
        let name = manifest::pack_name(&stamp, n, encrypted);
        let (id, obj) = upload(
            parts,
            remote,
            destination,
            &chain,
            &stamp,
            "pack",
            &name,
            &file,
            counts,
        )
        .await?;
        let index = new_packs.len();
        new_packs.push((id, obj));
        sent_now.extend(built.added.into_iter().map(|f| (f, index)));
    }
    counts.files_new = i64::try_from(sent_now.len()).unwrap_or(i64::MAX);

    let (_, mut snapshot) = upload(
        parts,
        remote,
        destination,
        &chain,
        &stamp,
        "snapshot",
        &manifest::snapshot_name(&stamp, encrypted),
        &snapshot_file,
        counts,
    )
    .await?;
    snapshot.db_size = Some(snapshot_db_size);
    counts.db_bytes = i64::try_from(snapshot.size).unwrap_or(i64::MAX);

    // The manifest: every current file, earlier ones from their packs.
    let sent_now_paths: HashMap<&str, usize> = sent_now
        .iter()
        .map(|(f, i)| (f.path.as_str(), *i))
        .collect();
    let old_pack_ids: Vec<i64> = {
        let mut ids: Vec<i64> = walked
            .iter()
            .filter(|f| !is_new(f))
            .map(|f| sent[&f.path].pack_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        ids.sort_unstable();
        ids
    };
    let old_packs = repo::backups::objects_by_ids(&db.read, &old_pack_ids)
        .await
        .map_err(internal)?;
    let mut pack_ids = Vec::new();
    let mut packs = Vec::new();
    let mut index_of: HashMap<i64, u32> = HashMap::new();
    for obj in &old_packs {
        pack_ids.push(obj.id);
        packs.push(ObjRef {
            name: obj.name.clone(),
            size: u64::try_from(obj.size).unwrap_or(0),
            sha256: obj.sha256.clone(),
            db_size: None,
        });
        index_of.insert(obj.id, packs.len() as u32);
    }
    let first_new = packs.len();
    for (id, obj) in &new_packs {
        pack_ids.push(*id);
        packs.push(obj.clone());
    }
    let mut files = Vec::new();
    for f in &walked {
        let pack = match sent_now_paths.get(f.path.as_str()) {
            Some(i) => (first_new + i + 1) as u32,
            None if !is_new(f) => match index_of.get(&sent[&f.path].pack_id) {
                Some(i) => *i,
                None => continue,
            },
            // Dropped from this run's packs.
            None => continue,
        };
        files.push(FileEntry {
            path: f.path.clone(),
            size: f.size,
            mtime_ns: f.mtime_ns,
            pack,
        });
    }
    let doc = Manifest {
        format: Manifest::FORMAT,
        stamp: stamp.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        encrypted,
        key_id: key_id.clone(),
        snapshot,
        packs,
        files,
        export: false,
    };
    let json = work.join(format!("{stamp}.json"));
    let body = serde_json::to_vec(&doc).map_err(internal)?;
    std::fs::write(&json, body)?;
    let manifest_file = work.join(format!("{stamp}.json.gz.sealed"));
    seal(json, manifest_file.clone(), true, passphrase.clone()).await?;
    let (manifest_id, _) = upload(
        parts,
        remote,
        destination,
        &chain,
        &stamp,
        "manifest",
        &manifest::manifest_name(&stamp, encrypted),
        &manifest_file,
        counts,
    )
    .await?;

    // 7. Success: the files sent, the links, the chain and the counter, in
    // one transaction.
    let in_manifest: HashSet<&str> = doc.files.iter().map(|f| f.path.as_str()).collect();
    let gone: Vec<String> = sent
        .keys()
        .filter(|p| !in_manifest.contains(p.as_str()))
        .cloned()
        .collect();
    let rows: Vec<(String, i64, i64, i64)> = sent_now
        .iter()
        .map(|(f, i)| {
            (
                f.path.clone(),
                i64::try_from(f.size).unwrap_or(i64::MAX),
                f.mtime_ns,
                new_packs[*i].0,
            )
        })
        .collect();
    let mut tx = db.write.begin().await.map_err(internal)?;
    repo::backups::link_manifest_packs(&mut tx, manifest_id, &pack_ids)
        .await
        .map_err(internal)?;
    if new_chain {
        repo::backups::clear_sent_files(&mut *tx)
            .await
            .map_err(internal)?;
        // Objects left at an earlier place are not counted, kept or
        // deleted from here on (they stay where they are).
        repo::backups::forget_other_places(&mut tx, destination.code(), &place)
            .await
            .map_err(internal)?;
    } else {
        repo::backups::delete_sent_files(&mut tx, &gone)
            .await
            .map_err(internal)?;
    }
    repo::backups::upsert_sent_files(&mut tx, &rows)
        .await
        .map_err(internal)?;
    let at = crate::db::timestamp(now);
    repo::settings::set(&mut *tx, LAST_SUCCESS_AT_KEY, &at)
        .await
        .map_err(internal)?;
    repo::settings::set(&mut *tx, LAST_GOOD_AT_KEY, &at)
        .await
        .map_err(internal)?;
    repo::settings::set(&mut *tx, LAST_SEQ_KEY, &seq)
        .await
        .map_err(internal)?;
    repo::settings::set(&mut *tx, CHAIN_KEY, &chain)
        .await
        .map_err(internal)?;
    repo::settings::set(&mut *tx, KEY_ID_KEY, &key_id)
        .await
        .map_err(internal)?;
    repo::settings::delete(&mut *tx, STALE_NOTIFIED_KEY)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    // 8. Retention; its failures are logged and retried next time.
    let keep = super::settings(db).await.map_err(internal)?.keep;
    match retention::apply(parts, remote, destination, keep).await {
        Ok((removed, freed)) => {
            counts.removed = i64::from(removed);
            counts.freed_bytes = i64::try_from(freed).unwrap_or(i64::MAX);
        }
        Err(err) => tracing::warn!(error = %format!("{err:#}"), "backup retention failed"),
    }
    Ok(Done::Success(stamp))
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

/// Free bytes on the data disk (a test may set them).
/// [`BackupError::DiskFull`] unless the data disk has `bytes` free and
/// [`DISK_MARGIN`] more, so a run never fills the disk the blog writes to.
pub(super) fn need_room(data_dir: &Path, bytes: u64) -> Result<(), BackupError> {
    if free_bytes(data_dir)? < bytes.saturating_add(DISK_MARGIN) {
        return Err(BackupError::DiskFull);
    }
    Ok(())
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

pub(super) fn free_bytes(data_dir: &Path) -> Result<u64, BackupError> {
    #[cfg(test)]
    if let Some(free) = tests::FAKE_FREE.with(std::cell::Cell::get) {
        return Ok(free);
    }
    Ok(crate::services::storage::disk_usage(data_dir)?.free)
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::app::AppState;
    use crate::config::{Config, Secret};
    use crate::services::backup::KEEP_KEY;
    use crate::services::remote::test_support::FsRemote;

    thread_local! {
        /// Free disk bytes [`free_bytes`] reports instead of the real ones.
        pub(in crate::services::backup) static FAKE_FREE: Cell<Option<u64>> =
            const { Cell::new(None) };
        /// Runs once, after the skip test and before the database snapshot.
        pub(in crate::services::backup) static BEFORE_SNAPSHOT: Cell<Option<Box<dyn FnOnce()>>> =
            const { Cell::new(None) };
        /// Runs once, after the files are listed and before they are packed.
        pub(in crate::services::backup) static AFTER_WALK: Cell<Option<Box<dyn FnOnce()>>> =
            const { Cell::new(None) };
    }

    pub(in crate::services::backup) const S3_VARS: &[(&str, &str)] = &[
        ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
        ("BACKUP_S3_BUCKET", "b"),
        ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
        ("BACKUP_S3_SECRET_KEY", "secret-key"),
    ];

    /// A blog with S3 configured (no passphrase) and an `FsRemote`.
    pub(in crate::services::backup) struct Fixture {
        pub dir: tempfile::TempDir,
        pub state: AppState,
        pub remote: FsRemote,
    }

    impl Fixture {
        pub async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("data").to_string_lossy().into_owned();
            let cfg = Config::from_lookup(|key| {
                if key == "DATA_DIR" {
                    return Some(data.clone());
                }
                S3_VARS
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            })
            .unwrap();
            let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
                .await
                .unwrap();
            let state = AppState::start(cfg, db).await.unwrap();
            let remote = FsRemote::new(dir.path().join("remote"));
            Self { dir, state, remote }
        }

        pub fn write(&self, rel: &str, body: &[u8]) {
            let path = self.state.cfg.data_dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }

        pub fn remove(&self, rel: &str) {
            std::fs::remove_file(self.state.cfg.data_dir.join(rel)).unwrap();
        }

        /// A run at `hours` after a fixed start.
        pub async fn run_with(&self, cfg: &Config, kind: RunKind, hours: i64) -> RunOutcome {
            let parts = BackupParts {
                cfg,
                ..self.state.backup_parts()
            };
            let now: Timestamp = "2026-12-12T09:00:00Z".parse().unwrap();
            run(
                &parts,
                &self.remote,
                kind,
                None,
                now + jiff::SignedDuration::from_hours(hours),
            )
            .await
            .unwrap()
        }

        /// A run through `remote` (another place) at `hours`.
        pub async fn run_on(&self, remote: &FsRemote, kind: RunKind, hours: i64) -> RunOutcome {
            let now: Timestamp = "2026-12-12T09:00:00Z".parse().unwrap();
            let at = now + jiff::SignedDuration::from_hours(hours);
            run(&self.state.backup_parts(), remote, kind, None, at)
                .await
                .unwrap()
        }

        pub async fn run(&self, kind: RunKind, hours: i64) -> RunOutcome {
            self.run_with(&self.state.cfg, kind, hours).await
        }

        pub fn remote_names(&self, prefix: &str) -> Vec<String> {
            self.remote
                .list(prefix)
                .unwrap()
                .into_iter()
                .map(|e| e.name)
                .collect()
        }

        pub async fn objects(&self, kind: &str) -> Vec<repo::backups::ObjectRow> {
            repo::backups::objects_of_kind(&self.state.db.read, "s3", kind)
                .await
                .unwrap()
        }

        pub async fn set_keep(&self, keep: u16) {
            repo::settings::set(&self.state.db.write, KEEP_KEY, &keep)
                .await
                .unwrap();
        }

        /// The manifest of `stamp`, read back from the remote.
        pub fn manifest(&self, stamp: &str, passphrase: Option<&str>) -> Manifest {
            let name = manifest::manifest_name(stamp, passphrase.is_some());
            let got = self.dir.path().join("got.json");
            crypt::open_file(
                &self.dir.path().join("remote").join(name),
                &got,
                true,
                passphrase,
            )
            .unwrap();
            serde_json::from_slice(&std::fs::read(got).unwrap()).unwrap()
        }

        pub fn calls(&self) -> Vec<String> {
            self.remote.calls.lock().unwrap().clone()
        }
    }

    fn success(outcome: &RunOutcome) -> String {
        match outcome {
            RunOutcome::Success { stamp, .. } => stamp.clone(),
            other => panic!("expected a success, got {other:?}"),
        }
    }

    fn base_files(f: &Fixture) {
        f.write("media/ab/1.jpg", b"one");
        f.write("media/ab/2.jpg", b"two two");
        f.write("media/cd/3.webp", b"three");
        f.write("pages/1/v1/index.html", b"<p>page</p>");
    }

    async fn sent_count(f: &Fixture) -> usize {
        repo::backups::sent_files(&f.state.db.read)
            .await
            .unwrap()
            .len()
    }

    fn tmp_backup_empty(f: &Fixture) -> bool {
        let dir = f.state.cfg.backup_tmp_dir();
        !dir.exists() || std::fs::read_dir(dir).unwrap().next().is_none()
    }

    #[tokio::test]
    async fn first_run_uploads_everything() {
        let f = Fixture::new().await;
        base_files(&f);
        let outcome = f.run(RunKind::Manual, 0).await;
        let stamp = success(&outcome);
        assert_eq!(stamp, "20261212T090000Z");

        assert_eq!(
            f.remote_names(""),
            [
                "manifests/20261212T090000Z.json.gz",
                "packs/20261212T090000Z-1.zip",
                "snapshots/20261212T090000Z.db.gz",
            ]
        );
        assert_eq!(f.objects("pack").await.len(), 1);
        assert_eq!(f.objects("snapshot").await.len(), 1);
        assert_eq!(f.objects("manifest").await.len(), 1);
        assert_eq!(sent_count(&f).await, 4);

        let m = f.manifest(&stamp, None);
        assert_eq!(m.files.len(), 4);
        assert_eq!(m.packs.len(), 1);
        assert!(m.files.iter().all(|e| e.pack == 1));
        assert_eq!(m.key_id, "plain");
        assert!(!m.encrypted);
        assert!(m.snapshot.db_size.unwrap() > 0);

        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.status, "success");
        assert_eq!(run.kind, "manual");
        assert_eq!(run.files_new, 4);
        assert_eq!(run.stamp.as_deref(), Some(stamp.as_str()));
        let total: i64 = f
            .remote
            .list("")
            .unwrap()
            .iter()
            .map(|e| e.size as i64)
            .sum();
        assert_eq!(run.bytes_sent, total);
        assert_eq!(run.db_bytes, f.objects("snapshot").await[0].size);
        let good: Option<String> = repo::settings::get(&f.state.db.read, LAST_GOOD_AT_KEY)
            .await
            .unwrap();
        assert!(good.is_some());
        assert!(tmp_backup_empty(&f));
        assert_eq!(
            f.state.backup_progress.load(Ordering::Relaxed),
            total as u64
        );
    }

    #[tokio::test]
    async fn second_run_sends_only_new_files() {
        let f = Fixture::new().await;
        base_files(&f);
        success(&f.run(RunKind::Manual, 0).await);
        f.write("media/ef/5.jpg", b"five");
        let stamp = success(&f.run(RunKind::Manual, 1).await);

        let packs = f.objects("pack").await;
        assert_eq!(packs.len(), 2);
        let second = dir_entries(&f.dir.path().join("remote").join(&packs[1].name));
        assert_eq!(second, ["media/ef/5.jpg"]);

        let m = f.manifest(&stamp, None);
        assert_eq!(m.files.len(), 5);
        assert_eq!(m.packs.len(), 2);
        let new = m.files.iter().find(|e| e.path == "media/ef/5.jpg").unwrap();
        assert_eq!(m.packs[new.pack as usize - 1].name, packs[1].name);
        let old = m.files.iter().find(|e| e.path == "media/ab/1.jpg").unwrap();
        assert_eq!(m.packs[old.pack as usize - 1].name, packs[0].name);
        assert_eq!(sent_count(&f).await, 5);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.files_new, 1);
    }

    fn dir_entries(zip: &Path) -> Vec<String> {
        let archive = zip::ZipArchive::new(std::fs::File::open(zip).unwrap()).unwrap();
        archive
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect()
    }

    #[tokio::test]
    async fn removed_file_leaves_the_manifest_and_sent_files() {
        let f = Fixture::new().await;
        base_files(&f);
        success(&f.run(RunKind::Manual, 0).await);
        f.remove("media/ab/2.jpg");
        let stamp = success(&f.run(RunKind::Manual, 1).await);
        let m = f.manifest(&stamp, None);
        assert_eq!(m.files.len(), 3);
        assert_eq!(sent_count(&f).await, 3);
        assert_eq!(f.objects("pack").await.len(), 1);
    }

    #[tokio::test]
    async fn scheduled_run_skips_without_change() {
        let f = Fixture::new().await;
        base_files(&f);
        success(&f.run(RunKind::Scheduled, 0).await);
        repo::settings::delete(&f.state.db.write, LAST_GOOD_AT_KEY)
            .await
            .unwrap();
        let before = f.calls().len();

        let outcome = f.run(RunKind::Scheduled, 6).await;
        let RunOutcome::Skipped { run_id } = outcome else {
            panic!("expected a skip, got {outcome:?}");
        };
        assert_eq!(f.calls().len(), before, "nothing uploaded");
        let row = repo::backups::last_run(&f.state.db.read, "scheduled")
            .await
            .unwrap()
            .unwrap();
        assert_eq!((row.id, row.status.as_str()), (run_id, "skipped"));
        let good: Option<String> = repo::settings::get(&f.state.db.read, LAST_GOOD_AT_KEY)
            .await
            .unwrap();
        assert!(good.is_some());

        // A manual run never skips.
        success(&f.run(RunKind::Manual, 7).await);
        assert_eq!(f.objects("manifest").await.len(), 2);

        // A content change or a new file means a scheduled run backs up.
        repo::users::insert(&f.state.db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        success(&f.run(RunKind::Scheduled, 12).await);
        f.write("media/zz/9.jpg", b"nine");
        success(&f.run(RunKind::Scheduled, 18).await);
        f.remove("media/zz/9.jpg");
        success(&f.run(RunKind::Scheduled, 24).await);
    }

    #[tokio::test]
    async fn snapshot_has_no_sessions_or_deliveries() {
        let f = Fixture::new().await;
        let db = &f.state.db;
        let user = repo::users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let post = repo::posts::insert(&db.write, user).await.unwrap();
        sqlx::query("INSERT INTO sessions (id, user_id, expires_at) VALUES ('hash', ?, 'x')")
            .bind(user)
            .execute(&db.write)
            .await
            .unwrap();
        sqlx::query("INSERT INTO notifications (kind, severity) VALUES ('k', 'info')")
            .execute(&db.write)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO notification_deliveries (notification_id, channel, last_error) \
             VALUES (1, 'email', 'smtp said no')",
        )
        .execute(&db.write)
        .await
        .unwrap();

        let mut cfg = (*f.state.cfg).clone();
        cfg.backup.passphrase = Some(Secret::new("a passphrase of words"));
        let stamp = success(&f.run_with(&cfg, RunKind::Manual, 0).await);

        let sealed = f
            .dir
            .path()
            .join("remote")
            .join(manifest::snapshot_name(&stamp, true));
        let copy = f.dir.path().join("copy.db");
        assert_eq!(
            crypt::open_file(&sealed, &copy, true, None)
                .unwrap_err()
                .code(),
            "passphrase"
        );
        crypt::open_file(&sealed, &copy, true, Some("a passphrase of words")).unwrap();
        let m = f.manifest(&stamp, Some("a passphrase of words"));
        assert_eq!(
            m.snapshot.db_size,
            Some(std::fs::metadata(&copy).unwrap().len())
        );

        use sqlx::Connection as _;
        let mut conn =
            sqlx::SqliteConnection::connect(&format!("sqlite://{}?mode=ro", copy.display()))
                .await
                .unwrap();
        let count = |table: &str| format!("SELECT COUNT(*) FROM {table}");
        for (table, want) in [
            ("sessions", 0),
            ("notification_deliveries", 0),
            ("notifications", 1),
        ] {
            let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count(table)))
                .fetch_one(&mut conn)
                .await
                .unwrap();
            assert_eq!(n, want, "{table}");
        }
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM posts")
            .fetch_all(&mut conn)
            .await
            .unwrap();
        assert_eq!(ids, [post]);
        // The live database keeps its rows.
        let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
            .fetch_one(&db.read)
            .await
            .unwrap();
        assert_eq!(live, 1);
    }

    #[tokio::test]
    async fn key_change_starts_new_chain() {
        let f = Fixture::new().await;
        base_files(&f);
        success(&f.run(RunKind::Manual, 0).await);
        let mut cfg = (*f.state.cfg).clone();
        cfg.backup.passphrase = Some(Secret::new("a passphrase of words"));
        let stamp = success(&f.run_with(&cfg, RunKind::Manual, 1).await);

        let m = f.manifest(&stamp, Some("a passphrase of words"));
        assert_eq!(m.files.len(), 4);
        assert_eq!(m.packs.len(), 1);
        assert!(m.packs[0].name.starts_with(&format!("packs/{stamp}-")));
        assert_eq!(m.key_id, crypt::key_id(Some("a passphrase of words")));
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.files_new, 4);
        let chain: String = repo::settings::get(&f.state.db.read, CHAIN_KEY)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            chain,
            format!(
                "{}{}:{stamp}",
                place_prefix(Destination::S3, &f.remote),
                m.key_id
            )
        );

        // No manifest's packs span two chains.
        for manifest in f.objects("manifest").await {
            let ids = repo::backups::manifest_pack_ids(&f.state.db.read, manifest.id)
                .await
                .unwrap();
            for pack in repo::backups::objects_by_ids(&f.state.db.read, &ids)
                .await
                .unwrap()
            {
                assert_eq!(pack.chain, manifest.chain);
            }
        }
        // Same key again: the chain goes on.
        f.write("media/ef/5.jpg", b"five");
        success(&f.run_with(&cfg, RunKind::Manual, 2).await);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.files_new, 1);
    }

    #[tokio::test]
    async fn new_place_starts_new_chain_and_forgets_the_old_one() {
        let f = Fixture::new().await;
        base_files(&f);
        f.set_keep(7).await;
        success(&f.run(RunKind::Manual, 0).await);
        success(&f.run(RunKind::Manual, 1).await);
        // Drive connected to another folder, or another bucket or prefix.
        let moved = FsRemote::new(f.dir.path().join("remote-2"));
        let stamp = success(&f.run_on(&moved, RunKind::Scheduled, 2).await);

        // Every file is sent again, to the new place.
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.files_new, 4);
        let names: Vec<String> = moved
            .list("")
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(
            names,
            [
                format!("manifests/{stamp}.json.gz"),
                format!("packs/{stamp}-1.zip"),
                format!("snapshots/{stamp}.db.gz"),
            ]
        );
        let chain: String = repo::settings::get(&f.state.db.read, CHAIN_KEY)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            chain,
            format!("{}plain:{stamp}", place_prefix(Destination::S3, &moved))
        );
        assert_ne!(
            place_prefix(Destination::S3, &moved),
            place_prefix(Destination::S3, &f.remote)
        );
        // Only the new place is counted, kept and cleaned up; the old one
        // is left as it was.
        for kind in ["manifest", "pack", "snapshot"] {
            let objects = f.objects(kind).await;
            assert_eq!(objects.len(), 1, "{kind}");
            assert_eq!(objects[0].chain, chain);
        }
        assert!(
            moved
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|c| !c.starts_with("delete"))
        );
        assert_eq!(f.remote_names("manifests/").len(), 2);

        // The new chain goes on at the new place.
        f.write("media/ef/5.jpg", b"five");
        success(&f.run_on(&moved, RunKind::Manual, 3).await);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.files_new, 1);
    }

    #[tokio::test]
    async fn files_gone_while_read_are_counted_and_sent_later() {
        let f = Fixture::new().await;
        base_files(&f);
        let gone = f.state.cfg.data_dir.join("media/ab/2.jpg");
        AFTER_WALK.set(Some(Box::new(move || std::fs::remove_file(gone).unwrap())));
        success(&f.run(RunKind::Manual, 0).await);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((run.files_new, run.files_dropped), (3, 1));
        // Back again: the next run sends it.
        f.write("media/ab/2.jpg", b"two two");
        success(&f.run(RunKind::Manual, 1).await);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((run.files_new, run.files_dropped), (1, 0));
    }

    #[tokio::test]
    async fn file_written_before_the_snapshot_is_in_the_backup() {
        // An upload commits its row after its file is written; the snapshot
        // may hold that row, so the file must be in the same backup.
        let f = Fixture::new().await;
        base_files(&f);
        let late = f.state.cfg.data_dir.join("media/ef/late.jpg");
        BEFORE_SNAPSHOT.set(Some(Box::new(move || {
            std::fs::create_dir_all(late.parent().unwrap()).unwrap();
            std::fs::write(late, b"late").unwrap();
        })));
        success(&f.run(RunKind::Manual, 0).await);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((run.files_new, run.files_dropped), (5, 0));
    }

    #[tokio::test]
    async fn file_grown_after_the_walk_is_dropped() {
        // Its pack entry would not match the size the manifest records, and
        // a restore would refuse the pack.
        let f = Fixture::new().await;
        base_files(&f);
        let grows = f.state.cfg.data_dir.join("media/ab/2.jpg");
        AFTER_WALK.set(Some(Box::new(move || {
            std::fs::write(grows, b"two two and more").unwrap()
        })));
        let stamp = success(&f.run(RunKind::Manual, 0).await);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((run.files_new, run.files_dropped), (3, 1));
        let m = f.manifest(&stamp, None);
        assert!(m.files.iter().all(|e| e.path != "media/ab/2.jpg"));
    }

    #[tokio::test]
    async fn failed_run_deletes_nothing() {
        let f = Fixture::new().await;
        base_files(&f);
        f.set_keep(7).await;
        for h in 0..7 {
            success(&f.run(RunKind::Manual, h).await);
        }
        let sent_before = repo::backups::sent_files(&f.state.db.read).await.unwrap();
        let names_before = f.remote_names("");
        f.write("media/ef/5.jpg", b"five");
        *f.remote.fail_on.lock().unwrap() =
            Some(("put manifests/".into(), BackupError::DriveUnauthorized));

        let outcome = f.run(RunKind::Manual, 7).await;
        let RunOutcome::Failed { run_id, code } = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert_eq!(code, "drive_unauthorized");
        assert!(!f.calls().iter().any(|c| c.starts_with("delete")));
        let names = f.remote_names("");
        assert!(names_before.iter().all(|n| names.contains(n)));
        assert_eq!(
            repo::backups::sent_files(&f.state.db.read).await.unwrap(),
            sent_before
        );
        // What was stored is recorded, for retention to remove later.
        assert_eq!(f.objects("pack").await.len(), 2);
        assert_eq!(f.objects("snapshot").await.len(), 8);
        assert_eq!(f.objects("manifest").await.len(), 7);
        let row = repo::backups::last_finished_backup(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.id, run_id);
        assert_eq!(row.status, "failed");
        assert_eq!(row.error.as_deref(), Some("drive_unauthorized"));
        assert!(tmp_backup_empty(&f));
    }

    #[tokio::test]
    async fn run_refuses_without_room() {
        let f = Fixture::new().await;
        base_files(&f);
        let db_size = std::fs::metadata(&f.state.cfg.database_path).unwrap().len();
        FAKE_FREE.with(|c| c.set(Some(2 * db_size + DISK_MARGIN - 1)));
        let outcome = f.run(RunKind::Manual, 0).await;
        FAKE_FREE.with(|c| c.set(None));
        let RunOutcome::Failed { code, .. } = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert_eq!(code, "disk_full");
        assert!(f.calls().is_empty());
        assert!(tmp_backup_empty(&f));
        let row = repo::backups::last_finished_backup(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.error.as_deref(), Some("disk_full"));
    }

    #[tokio::test]
    async fn run_stops_before_a_pack_without_room() {
        // Room for the snapshot, then the disk fills before the files are
        // packed: nothing is built or sent, and the working folder is gone.
        let f = Fixture::new().await;
        base_files(&f);
        AFTER_WALK.set(Some(Box::new(|| {
            FAKE_FREE.with(|c| c.set(Some(DISK_MARGIN)));
        })));
        let outcome = f.run(RunKind::Manual, 0).await;
        FAKE_FREE.with(|c| c.set(None));
        let RunOutcome::Failed { code, .. } = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert_eq!(code, "disk_full");
        assert!(f.objects("pack").await.is_empty());
        assert!(f.objects("snapshot").await.is_empty());
        assert!(tmp_backup_empty(&f));
    }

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

    #[tokio::test]
    async fn same_second_gets_the_next_stamp() {
        let f = Fixture::new().await;
        base_files(&f);
        assert_eq!(
            success(&f.run(RunKind::Manual, 0).await),
            "20261212T090000Z"
        );
        assert_eq!(
            success(&f.run(RunKind::Manual, 0).await),
            "20261212T090001Z"
        );
    }

    #[tokio::test]
    async fn backup_busy_while_export_running() {
        let f = Fixture::new().await;
        repo::backups::insert_run(&f.state.db.write, RunKind::Export.code(), "download", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(RunKind::Export.code(), "export");
        let err = run(
            &f.state.backup_parts(),
            &f.remote,
            RunKind::Manual,
            None,
            Timestamp::now(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), "busy");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_runs")
            .fetch_one(&f.state.db.read)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn busy_while_cleanup_running() {
        let f = Fixture::new().await;
        repo::cleanup::insert_running(
            &f.state.db.write,
            "trash",
            &serde_json::json!(["1"]),
            1,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let err = run(
            &f.state.backup_parts(),
            &f.remote,
            RunKind::Manual,
            None,
            Timestamp::now(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), "busy");
        assert!(
            repo::backups::last_run(&f.state.db.read, "manual")
                .await
                .unwrap()
                .is_none()
        );

        // And while another backup runs.
        sqlx::query("UPDATE cleanup_runs SET status = 'done'")
            .execute(&f.state.db.write)
            .await
            .unwrap();
        repo::backups::insert_run(&f.state.db.write, "scheduled", "s3", None)
            .await
            .unwrap()
            .unwrap();
        let err = run(
            &f.state.backup_parts(),
            &f.remote,
            RunKind::Manual,
            None,
            Timestamp::now(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), "busy");
    }

    #[tokio::test]
    async fn cleanup_refused_while_backup_running() {
        use crate::services::ServiceError;
        use crate::services::cleanup::{self, Tool};
        let f = Fixture::new().await;
        let id = repo::users::insert(&f.state.db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let user = repo::users::find_by_id(&f.state.db.read, id)
            .await
            .unwrap()
            .unwrap();
        repo::backups::insert_run(&f.state.db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        let err = cleanup::start(&f.state, &user, Tool::Revisions, vec!["1".into()])
            .await
            .unwrap_err();
        assert!(matches!(err, ServiceError::BackupRunning), "{err:?}");
        assert!(
            repo::cleanup::running(&f.state.db.read)
                .await
                .unwrap()
                .is_none()
        );
    }

    async fn row_status(f: &Fixture, run_id: i64) -> String {
        repo::backups::runs_page(&f.state.db, 1, 100)
            .await
            .unwrap()
            .0
            .into_iter()
            .find(|r| r.id == run_id)
            .unwrap()
            .status
    }

    #[tokio::test]
    async fn panic_in_remote_fails_the_run() {
        let f = Fixture::new().await;
        base_files(&f);
        *f.remote.on_put.lock().unwrap() = Some(Box::new(|_| panic!("remote bug")));
        let outcome = f.run(RunKind::Manual, 0).await;
        let RunOutcome::Failed { run_id, code } = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert_eq!(code, "io");
        assert_eq!(row_status(&f, run_id).await, "failed");
        assert!(tmp_backup_empty(&f));
        // The turn is free again.
        success(&f.run(RunKind::Manual, 1).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropped_run_is_interrupted_and_cleaned() {
        let f = std::sync::Arc::new(Fixture::new().await);
        base_files(&f);
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        *f.remote.on_put.lock().unwrap() = Some(Box::new(move |_| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        }));
        let running = f.clone();
        let task = tokio::spawn(async move { running.run(RunKind::Manual, 0).await });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        // The run is inside its first upload, with the snapshot on disk.
        assert!(!tmp_backup_empty(&f));
        task.abort();
        release_tx.send(()).unwrap();
        assert!(task.await.unwrap_err().is_cancelled());

        let run_id = repo::backups::last_run(&f.state.db.read, "manual")
            .await
            .unwrap()
            .unwrap()
            .id;
        for _ in 0..200 {
            if row_status(&f, run_id).await != "running" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(row_status(&f, run_id).await, "interrupted");
        for _ in 0..200 {
            if tmp_backup_empty(&f) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(tmp_backup_empty(&f));
        success(&f.run(RunKind::Manual, 1).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_on_the_server_runtime() {
        let f = Fixture::new().await;
        base_files(&f);
        let stamp = success(&f.run(RunKind::Manual, 0).await);
        assert_eq!(f.manifest(&stamp, None).files.len(), 4);
    }

    #[tokio::test]
    async fn leftover_work_files_are_replaced() {
        let f = Fixture::new().await;
        base_files(&f);
        // A copy left by a stop at the same stamp: `VACUUM INTO` would
        // refuse to overwrite it.
        let work = f.state.cfg.backup_tmp_dir();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("20261212T090000Z.db"), b"old").unwrap();
        std::fs::write(work.join("pack-1.zip"), b"old").unwrap();
        success(&f.run(RunKind::Manual, 0).await);
        assert!(tmp_backup_empty(&f));
    }

    #[tokio::test]
    async fn good_times_use_the_run_time() {
        let f = Fixture::new().await;
        base_files(&f);
        success(&f.run(RunKind::Scheduled, 0).await);
        let at: String = repo::settings::get(&f.state.db.read, LAST_SUCCESS_AT_KEY)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(at, "2026-12-12T09:00:00.000Z");
        assert!(matches!(
            f.run(RunKind::Scheduled, 6).await,
            RunOutcome::Skipped { .. }
        ));
        let good: String = repo::settings::get(&f.state.db.read, LAST_GOOD_AT_KEY)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(good, "2026-12-12T15:00:00.000Z");
    }

    #[tokio::test]
    async fn without_destination_nothing_starts() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_string_lossy().into_owned();
        let cfg = Config::from_lookup(|key| (key == "DATA_DIR").then(|| data.clone())).unwrap();
        let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        let state = AppState::start(cfg, db).await.unwrap();
        let remote = FsRemote::new(dir.path().join("remote"));
        let err = run(
            &state.backup_parts(),
            &remote,
            RunKind::Manual,
            None,
            Timestamp::now(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), "not_configured");
    }
}
