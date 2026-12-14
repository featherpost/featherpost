//! The steps of one backup run (spec "The run", steps 1 to 8) in order:
//! the preconditions, the chain, the skip test, the snapshot and the
//! packs are here; the manifest, the bookkeeping and retention are in
//! `run_finish.rs`. The turn and the cleanup (step 9) are in `run.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use jiff::Timestamp;

use super::manifest::{self, ObjRef, WalkedFile};
use super::pack::PACK_LIMIT;
use super::run::{
    CHAIN_KEY, LAST_GOOD_AT_KEY, LAST_SEQ_KEY, RunKind, STALE_NOTIFIED_KEY, place_prefix,
};
use super::run_finish::{apply_retention, record_success, send_manifest};
use super::work::{
    blocking, build_pack, file_work, internal, need_room, pack_bytes, passphrase, remove_work, seal,
};
use super::{BackupError, BackupParts, Destination, crypt};
use crate::db::Db;
use crate::repo;
use crate::repo::backups::{NewObject, RunCounts, SentFile};
use crate::services::remote::Remote;

/// How the steps ended; [`run`](super::run::run) records it.
pub(super) enum Done {
    Skipped,
    Success(String),
}

/// What every step of one run reads.
pub(super) struct Run<'a, 'p> {
    pub(super) parts: &'a BackupParts<'p>,
    pub(super) remote: &'a dyn Remote,
    pub(super) destination: Destination,
    pub(super) run_id: i64,
    pub(super) now: Timestamp,
    /// The working folder.
    pub(super) work: &'a Path,
    pub(super) passphrase: Option<String>,
    pub(super) encrypted: bool,
}

/// The chain the run adds to (step 2).
pub(super) struct Chain {
    /// `<destination>:<place>:<key_id>:<stamp of the chain's first run>`.
    pub(super) id: String,
    /// `<destination>:<place>:` ([`place_prefix`]).
    pub(super) place: String,
    pub(super) key_id: String,
    /// The stamp of this run.
    pub(super) stamp: String,
    /// Whether the run starts the chain.
    pub(super) new: bool,
    /// The files the chain sent before (none for a new chain).
    pub(super) sent: HashMap<String, SentFile>,
}

/// The packs the run sent (steps 5 and 6).
pub(super) struct Packs {
    /// Each new pack's object id and reference, in order.
    pub(super) new: Vec<(i64, ObjRef)>,
    /// Each file sent and the index of its pack in `new`.
    pub(super) files: Vec<(WalkedFile, usize)>,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn steps(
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
    let run = Run {
        parts,
        remote,
        destination,
        run_id,
        now,
        work,
        passphrase,
        encrypted,
    };

    // 2. Chain: a new one when the destination, the place there (another
    // Drive folder, S3 bucket, prefix or endpoint) or the key changed since
    // the last success.
    let chain = start_chain(&run).await?;

    // 3. Skip test (scheduled runs): nothing changed in the database or
    // the files since the last good run of this chain.
    let seq = repo::backups::content_seq(&db.read)
        .await
        .map_err(internal)?;
    if kind == RunKind::Scheduled && !chain.new && skip_unchanged(&run, &chain, seq).await? {
        return Ok(Done::Skipped);
    }
    #[cfg(test)]
    if let Some(hook) = super::test_support::BEFORE_SNAPSHOT.take() {
        hook();
    }

    // 4. Snapshot: a copy of the database without sessions and delivery
    // errors, gzipped and sealed.
    let (snapshot_file, snapshot_db_size) = snapshot(&run, &chain.stamp).await?;

    // The files are listed after the snapshot: a file is written before the
    // row that points to it is committed, so every file a row of the
    // snapshot points to is in this listing. Files added since are harmless
    // extras.
    let data_dir = cfg.data_dir.clone();
    let walked = file_work(move || Ok(manifest::walk(&data_dir)?)).await?;
    #[cfg(test)]
    if let Some(hook) = super::test_support::AFTER_WALK.take() {
        hook();
    }
    let new_files: Vec<WalkedFile> = walked
        .iter()
        .filter(|f| is_new(&chain.sent, f))
        .cloned()
        .collect();

    // 5 and 6. New files into packs, each uploaded before the next is built.
    let packs = send_packs(&run, &chain, new_files, counts).await?;
    counts.files_new = i64::try_from(packs.files.len()).unwrap_or(i64::MAX);

    let (_, mut snapshot) = upload(
        &run,
        &chain,
        "snapshot",
        &manifest::snapshot_name(&chain.stamp, encrypted),
        &snapshot_file,
        counts,
    )
    .await?;
    snapshot.db_size = Some(snapshot_db_size);
    counts.db_bytes = i64::try_from(snapshot.size).unwrap_or(i64::MAX);

    // The manifest: every current file, earlier ones from their packs.
    let (doc, manifest_id, pack_ids) =
        send_manifest(&run, &chain, walked, snapshot, &packs, counts).await?;

    // 7. Success: the files sent, the links, the chain and the counter, in
    // one transaction.
    record_success(&run, &chain, &doc, manifest_id, &pack_ids, packs, seq).await?;

    // 8. Retention; its failures are logged and retried next time.
    apply_retention(&run, counts).await?;
    Ok(Done::Success(chain.stamp))
}

/// Whether the walked file `f` is new or changed since the chain sent it.
pub(super) fn is_new(sent: &HashMap<String, SentFile>, f: &WalkedFile) -> bool {
    sent.get(&f.path)
        .is_none_or(|s| i64::try_from(f.size).ok() != Some(s.size) || s.mtime_ns != f.mtime_ns)
}

/// Step 2: the chain of this run, its stamp and what the chain sent.
async fn start_chain(run: &Run<'_, '_>) -> Result<Chain, BackupError> {
    let db = run.parts.db;
    let key_id = crypt::key_id(run.passphrase.as_deref());
    let stamp = free_stamp(db, run.destination, run.now).await?;
    let stored: Option<String> = repo::settings::get(&db.read, CHAIN_KEY)
        .await
        .map_err(internal)?;
    let place = place_prefix(run.destination, run.remote);
    let prefix = format!("{place}{key_id}:");
    let (id, new) = match stored {
        Some(chain) if chain.starts_with(&prefix) => (chain, false),
        _ => (format!("{prefix}{stamp}"), true),
    };
    let sent: HashMap<String, SentFile> = if new {
        HashMap::new()
    } else {
        repo::backups::sent_files(&db.read)
            .await
            .map_err(internal)?
    };
    Ok(Chain {
        id,
        place,
        key_id,
        stamp,
        new,
        sent,
    })
}

/// Step 3: when the content counter is `seq` as at the last good run and
/// the files are those the chain sent, record a good run and say so.
async fn skip_unchanged(run: &Run<'_, '_>, chain: &Chain, seq: i64) -> Result<bool, BackupError> {
    let db = run.parts.db;
    let data_dir = run.parts.cfg.data_dir.clone();
    let walked = file_work(move || Ok(manifest::walk(&data_dir)?)).await?;
    let last_seq: Option<i64> = repo::settings::get(&db.read, LAST_SEQ_KEY)
        .await
        .map_err(internal)?;
    let same_set = walked.len() == chain.sent.len();
    if last_seq == Some(seq) && same_set && !walked.iter().any(|f| is_new(&chain.sent, f)) {
        let mut tx = db.write.begin().await.map_err(internal)?;
        repo::settings::set(&mut *tx, LAST_GOOD_AT_KEY, &crate::db::timestamp(run.now))
            .await
            .map_err(internal)?;
        repo::settings::delete(&mut *tx, STALE_NOTIFIED_KEY)
            .await
            .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        return Ok(true);
    }
    Ok(false)
}

/// Step 4: the sealed snapshot file and the size of the database copy.
async fn snapshot(run: &Run<'_, '_>, stamp: &str) -> Result<(PathBuf, u64), BackupError> {
    let (db, work) = (run.parts.db, run.work);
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
    seal(raw, snapshot_file.clone(), true, run.passphrase.clone()).await?;
    Ok((snapshot_file, snapshot_db_size))
}

/// Steps 5 and 6: `new_files` into packs, each uploaded before the next
/// is built.
async fn send_packs(
    run: &Run<'_, '_>,
    chain: &Chain,
    new_files: Vec<WalkedFile>,
    counts: &mut RunCounts,
) -> Result<Packs, BackupError> {
    let (cfg, work) = (run.parts.cfg, run.work);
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
            if run.encrypted {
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
                run_id = run.run_id,
                files = built.dropped,
                "files changed or vanished while read; the next run sends them"
            );
        }
        if built.added.is_empty() {
            continue;
        }
        let file = if run.encrypted {
            let sealed = work.join(format!("pack-{n}.zip.sealed"));
            seal(zip, sealed.clone(), false, run.passphrase.clone()).await?;
            sealed
        } else {
            zip
        };
        let name = manifest::pack_name(&chain.stamp, n, run.encrypted);
        let (id, obj) = upload(run, chain, "pack", &name, &file, counts).await?;
        let index = new_packs.len();
        new_packs.push((id, obj));
        sent_now.extend(built.added.into_iter().map(|f| (f, index)));
    }
    Ok(Packs {
        new: new_packs,
        files: sent_now,
    })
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
pub(super) async fn upload(
    run: &Run<'_, '_>,
    chain: &Chain,
    kind: &str,
    name: &str,
    file: &Path,
    counts: &mut RunCounts,
) -> Result<(i64, ObjRef), BackupError> {
    let (parts, remote, destination) = (run.parts, run.remote, run.destination);
    let path = file.to_path_buf();
    let (size, sha256) = file_work(move || Ok(crypt::sha256_file(&path)?)).await?;
    let remote_id = blocking(|| remote.put(name, file, size, &sha256))?;
    let mut conn = parts.db.write.acquire().await.map_err(internal)?;
    let id = repo::backups::insert_object(
        &mut conn,
        &NewObject {
            destination: destination.code().to_string(),
            chain: chain.id.clone(),
            kind: kind.to_string(),
            name: name.to_string(),
            remote_id,
            stamp: chain.stamp.clone(),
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
