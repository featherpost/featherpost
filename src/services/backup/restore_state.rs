//! The local backup state after a restore: rebuilt from the destination so
//! the restored blog continues the same chain, or forgotten after a
//! restore from a downloaded file or a failed rebuild.

use std::collections::{HashMap, HashSet};

use super::manifest::{FileEntry, Manifest, ObjRef};
use super::restore_fetch::{Kind, Scratch, parse_name, read_manifest, stamp_time};
use super::run::{CHAIN_KEY, KEY_ID_KEY, LAST_GOOD_AT_KEY, LAST_SEQ_KEY, place_prefix};
use super::work::blocking;
use super::{BackupError, DESTINATION_KEY, Destination, LAST_SUCCESS_AT_KEY};
use crate::db::Db;
use crate::repo;
use crate::repo::backups::{NewObject, RunCounts};
use crate::services::remote::{Remote, RemoteEntry};

/// The run that took the restored snapshot was `running` in it: a backup
/// or an export ends as a success with the backup's stamp; a
/// `restore_check` (its snapshot taken mid-check) as interrupted. Without
/// this, the next start would mark it interrupted.
pub(super) async fn settle_snapshot_run(
    conn: &mut sqlx::SqliteConnection,
    restored: &Manifest,
    listing: &[RemoteEntry],
) -> anyhow::Result<()> {
    let Some(run) = repo::backups::running_run(&mut *conn).await? else {
        return Ok(());
    };
    if run.kind == "restore_check" {
        repo::backups::finish_run(
            &mut *conn,
            run.id,
            "interrupted",
            &RunCounts::default(),
            None,
            None,
        )
        .await
    } else {
        let counts = sent_by(restored, listing);
        repo::backups::finish_run(
            &mut *conn,
            run.id,
            "success",
            &counts,
            Some(&restored.stamp),
            None,
        )
        .await
    }
}

/// After a restore from a downloaded copy (spec "`fpost restore --file`"):
/// the file is not a destination, so nothing is rebuilt from it. The sent
/// files and the chain are forgotten: the next backup to Drive or S3 starts
/// a new chain and sends every file once. The other backup tables are kept;
/// the export that made the file ends as a success, as after a rebuild.
pub(super) async fn forget_after_file(
    db: &Db,
    remote: &dyn Remote,
    restored: &Manifest,
) -> anyhow::Result<()> {
    let listing = blocking(|| remote.list(""))?;
    let mut tx = db.write.begin().await?;
    settle_snapshot_run(&mut tx, restored, &listing).await?;
    repo::backups::clear_sent_files(&mut *tx).await?;
    repo::settings::delete(&mut *tx, CHAIN_KEY).await?;
    tx.commit().await?;
    Ok(())
}

/// After a failed rebuild: forget the destination's objects (retention
/// then deletes nothing it cannot account for), the sent files and the
/// chain, so the next backup starts a new chain.
pub(super) async fn forget_chain(db: &Db, destination: Destination) -> anyhow::Result<()> {
    let mut tx = db.write.begin().await?;
    repo::backups::forget_destination(&mut tx, destination.code()).await?;
    repo::settings::delete(&mut *tx, CHAIN_KEY).await?;
    tx.commit().await?;
    Ok(())
}

/// Rebuild the local backup state of `destination` after a restore, so the
/// restored blog continues the same chain and retention sees every remote
/// backup:
/// - `backup_objects` from a full remote listing. A manifest that cannot be
///   decrypted, or that belongs to another key, is `unreadable` (the
///   retention hold rule); the snapshots and packs that readable manifests
///   describe get their SHA-256 and the restored chain.
/// - `backup_manifest_packs` for every readable manifest.
/// - `backup_files` from the `restored` manifest (the restore set its
///   mtimes), so the next run sends no pack.
/// - The run the snapshot was taken by (left `running` in it) ends as a
///   success with its stamp.
/// - Settings: `backup_destination`, `backup_chain`
///   (`<destination>:<place>:<key_id>:<oldest readable stamp>`, as a run
///   writes it), `backup_key_id`,
///   `backup_last_seq` (the restored change counter, so an unchanged blog
///   skips its next scheduled run), and `backup_last_success_at` and
///   `backup_last_good_at` (the backup's time).
pub async fn rebuild_state(
    db: &Db,
    remote: &dyn Remote,
    destination: Destination,
    passphrase: Option<&str>,
    restored: &Manifest,
) -> anyhow::Result<()> {
    let dest = destination.code();
    let listing = blocking(|| remote.list(""))?;
    let mut entries: Vec<(Kind, &str, &RemoteEntry)> = listing
        .iter()
        .filter_map(|e| parse_name(&e.name).map(|(kind, stamp)| (kind, stamp, e)))
        .collect();
    entries.sort_by(|a, b| (a.1, &a.2.name).cmp(&(b.1, &b.2.name)));

    // Every manifest: the restored one as it is, the others read again and
    // reduced to their snapshot and packs (their file lists can be long).
    let scratch = Scratch::outside("rebuild")?;
    let mut readable: Vec<(&str, Described)> = Vec::new();
    let mut unreadable: HashSet<&str> = HashSet::new();
    for (kind, stamp, entry) in &entries {
        if *kind != Kind::Manifest {
            continue;
        }
        if *stamp == restored.stamp {
            readable.push((&entry.name, Described::of(restored)));
            continue;
        }
        match blocking(|| read_manifest(remote, entry, scratch.path(), passphrase)) {
            Ok(m) if m.key_id == restored.key_id => {
                readable.push((&entry.name, Described::of(&m)));
            }
            Ok(_) | Err(BackupError::Passphrase | BackupError::Integrity(_)) => {
                unreadable.insert(&entry.name);
            }
            Err(err) => return Err(err.into()),
        }
    }
    drop(scratch);

    let start = readable
        .iter()
        .map(|(_, m)| m.stamp.as_str())
        .min()
        .unwrap_or(&restored.stamp);
    // The format of `run`'s chains, at the place `remote` writes to.
    let place = place_prefix(destination, remote);
    let chain = format!("{place}{}:{start}", restored.key_id);
    let other_chain = format!("{place}unknown");
    let mut known: HashMap<&str, &str> = HashMap::new();
    for (name, m) in &readable {
        known.insert(name, "");
        known.insert(&m.snapshot.name, &m.snapshot.sha256);
        for p in &m.packs {
            known.insert(&p.name, &p.sha256);
        }
    }

    let mut tx = db.write.begin().await?;
    repo::backups::forget_destination(&mut tx, dest).await?;
    let mut ids: HashMap<&str, i64> = HashMap::new();
    for (kind, stamp, entry) in &entries {
        let sha256 = known.get(entry.name.as_str());
        let id = repo::backups::insert_object(
            &mut tx,
            &NewObject {
                destination: dest.to_string(),
                chain: if sha256.is_some() {
                    &chain
                } else {
                    &other_chain
                }
                .clone(),
                kind: kind.code().to_string(),
                name: entry.name.clone(),
                remote_id: entry.id.clone(),
                stamp: stamp.to_string(),
                size: i64::try_from(entry.size).unwrap_or(i64::MAX),
                sha256: sha256.copied().unwrap_or_default().to_string(),
                unreadable: unreadable.contains(entry.name.as_str()),
            },
        )
        .await?;
        ids.insert(&entry.name, id);
    }
    for (name, m) in &readable {
        let packs: Vec<i64> = m
            .packs
            .iter()
            .filter_map(|p| ids.get(p.name.as_str()).copied())
            .collect();
        repo::backups::link_manifest_packs(&mut tx, ids[name], &packs).await?;
    }
    let pack_of = |f: &FileEntry| -> Option<i64> {
        let p = restored
            .packs
            .get(usize::try_from(f.pack).ok()?.checked_sub(1)?)?;
        ids.get(p.name.as_str()).copied()
    };
    let files: Vec<(String, i64, i64, i64)> = restored
        .files
        .iter()
        .filter_map(|f| {
            Some((
                f.path.clone(),
                i64::try_from(f.size).ok()?,
                f.mtime_ns,
                pack_of(f)?,
            ))
        })
        .collect();
    repo::backups::upsert_sent_files(&mut tx, &files).await?;

    settle_snapshot_run(&mut tx, restored, &listing).await?;

    let seq = repo::backups::content_seq(&mut *tx).await?;
    repo::settings::set(&mut *tx, DESTINATION_KEY, &dest).await?;
    repo::settings::set(&mut *tx, CHAIN_KEY, &chain).await?;
    repo::settings::set(&mut *tx, KEY_ID_KEY, &restored.key_id).await?;
    repo::settings::set(&mut *tx, LAST_SEQ_KEY, &seq).await?;
    if let Some(at) = stamp_time(&restored.stamp) {
        let at = crate::db::timestamp(at);
        repo::settings::set(&mut *tx, LAST_SUCCESS_AT_KEY, &at).await?;
        repo::settings::set(&mut *tx, LAST_GOOD_AT_KEY, &at).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The parts of a readable manifest the rebuild needs.
pub(super) struct Described {
    stamp: String,
    snapshot: ObjRef,
    packs: Vec<ObjRef>,
}

impl Described {
    fn of(m: &Manifest) -> Self {
        Self {
            stamp: m.stamp.clone(),
            snapshot: m.snapshot.clone(),
            packs: m.packs.clone(),
        }
    }
}

/// What the run that made `m` sent: its own packs, the snapshot and the
/// manifest.
pub(super) fn sent_by(m: &Manifest, listing: &[RemoteEntry]) -> RunCounts {
    let own = |name: &str| parse_name(name).is_some_and(|(_, stamp)| stamp == m.stamp);
    let new_packs: HashSet<u32> = (1..=m.packs.len() as u32)
        .filter(|i| own(&m.packs[*i as usize - 1].name))
        .collect();
    let manifest_size: u64 = listing
        .iter()
        .filter(|e| own(&e.name) && parse_name(&e.name).is_some_and(|(k, _)| k == Kind::Manifest))
        .map(|e| e.size)
        .sum();
    let pack_bytes: u64 = m
        .packs
        .iter()
        .filter(|p| own(&p.name))
        .map(|p| p.size)
        .sum();
    let as_i64 = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    RunCounts {
        db_bytes: as_i64(m.snapshot.size),
        files_new: as_i64(
            m.files
                .iter()
                .filter(|f| new_packs.contains(&f.pack))
                .count() as u64,
        ),
        // Not in the manifest: the files it left out are unknown here.
        files_dropped: 0,
        bytes_sent: as_i64(pack_bytes + m.snapshot.size + manifest_size),
        removed: 0,
        freed_bytes: 0,
    }
}
