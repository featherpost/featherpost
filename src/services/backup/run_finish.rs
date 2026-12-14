//! The end of one backup run (spec "The run", steps 6 to 8): the
//! manifest, the bookkeeping of a success, and retention. The steps
//! before are in `run_steps.rs`.

use std::collections::{HashMap, HashSet};

use super::manifest::{self, FileEntry, Manifest, ObjRef, WalkedFile};
use super::run::{CHAIN_KEY, KEY_ID_KEY, LAST_GOOD_AT_KEY, LAST_SEQ_KEY, STALE_NOTIFIED_KEY};
use super::run_steps::{Chain, Packs, Run, is_new, upload};
use super::work::{internal, seal};
use super::{BackupError, LAST_SUCCESS_AT_KEY, retention};
use crate::repo;
use crate::repo::backups::RunCounts;

/// Write, seal and upload the manifest: every current file of `walked`,
/// earlier ones from their packs. Returns the manifest, its object id
/// and the ids of its packs, in order.
pub(super) async fn send_manifest(
    run: &Run<'_, '_>,
    chain: &Chain,
    walked: Vec<WalkedFile>,
    snapshot: ObjRef,
    packs: &Packs,
    counts: &mut RunCounts,
) -> Result<(Manifest, i64, Vec<i64>), BackupError> {
    let (db, work) = (run.parts.db, run.work);
    let (sent, stamp) = (&chain.sent, &chain.stamp);
    let sent_now_paths: HashMap<&str, usize> = packs
        .files
        .iter()
        .map(|(f, i)| (f.path.as_str(), *i))
        .collect();
    let old_pack_ids: Vec<i64> = {
        let mut ids: Vec<i64> = walked
            .iter()
            .filter(|f| !is_new(sent, f))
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
    let mut refs = Vec::new();
    let mut index_of: HashMap<i64, u32> = HashMap::new();
    for obj in &old_packs {
        pack_ids.push(obj.id);
        refs.push(ObjRef {
            name: obj.name.clone(),
            size: u64::try_from(obj.size).unwrap_or(0),
            sha256: obj.sha256.clone(),
            db_size: None,
        });
        index_of.insert(obj.id, refs.len() as u32);
    }
    let first_new = refs.len();
    for (id, obj) in &packs.new {
        pack_ids.push(*id);
        refs.push(obj.clone());
    }
    // The listing is not needed after this: its paths move into the
    // manifest rather than being copied (tens of thousands of them).
    let mut files = Vec::with_capacity(walked.len());
    for f in walked {
        let pack = match sent_now_paths.get(f.path.as_str()) {
            Some(i) => (first_new + i + 1) as u32,
            None if !is_new(sent, &f) => match index_of.get(&sent[&f.path].pack_id) {
                Some(i) => *i,
                None => continue,
            },
            // Dropped from this run's packs.
            None => continue,
        };
        files.push(FileEntry {
            path: f.path,
            size: f.size,
            mtime_ns: f.mtime_ns,
            pack,
        });
    }
    let doc = Manifest {
        format: Manifest::FORMAT,
        stamp: stamp.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        encrypted: run.encrypted,
        key_id: chain.key_id.clone(),
        snapshot,
        packs: refs,
        files,
        export: false,
    };
    let json = work.join(format!("{stamp}.json"));
    // Written as it is serialised, never whole in memory.
    let mut out = std::io::BufWriter::new(std::fs::File::create(&json)?);
    serde_json::to_writer(&mut out, &doc).map_err(internal)?;
    std::io::Write::flush(&mut out)?;
    drop(out);
    let manifest_file = work.join(format!("{stamp}.json.gz.sealed"));
    seal(json, manifest_file.clone(), true, run.passphrase.clone()).await?;
    let (manifest_id, _) = upload(
        run,
        chain,
        "manifest",
        &manifest::manifest_name(stamp, run.encrypted),
        &manifest_file,
        counts,
    )
    .await?;
    Ok((doc, manifest_id, pack_ids))
}

/// Step 7: record the success in one transaction: the files sent, the
/// manifest's links to `pack_ids`, the chain and the counter `seq`.
pub(super) async fn record_success(
    run: &Run<'_, '_>,
    chain: &Chain,
    doc: &Manifest,
    manifest_id: i64,
    pack_ids: &[i64],
    packs: Packs,
    seq: i64,
) -> Result<(), BackupError> {
    let db = run.parts.db;
    let in_manifest: HashSet<&str> = doc.files.iter().map(|f| f.path.as_str()).collect();
    let gone: Vec<String> = chain
        .sent
        .keys()
        .filter(|p| !in_manifest.contains(p.as_str()))
        .cloned()
        .collect();
    let Packs {
        new: new_packs,
        files: sent_now,
    } = packs;
    let rows: Vec<(String, i64, i64, i64)> = sent_now
        .into_iter()
        .map(|(f, i)| {
            (
                f.path,
                i64::try_from(f.size).unwrap_or(i64::MAX),
                f.mtime_ns,
                new_packs[i].0,
            )
        })
        .collect();
    let mut tx = db.write.begin().await.map_err(internal)?;
    repo::backups::link_manifest_packs(&mut tx, manifest_id, pack_ids)
        .await
        .map_err(internal)?;
    if chain.new {
        repo::backups::clear_sent_files(&mut *tx)
            .await
            .map_err(internal)?;
        // Objects left at an earlier place are not counted, kept or
        // deleted from here on (they stay where they are).
        repo::backups::forget_other_places(&mut tx, run.destination.code(), &chain.place)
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
    let at = crate::db::timestamp(run.now);
    repo::settings::set(&mut *tx, LAST_SUCCESS_AT_KEY, &at)
        .await
        .map_err(internal)?;
    repo::settings::set(&mut *tx, LAST_GOOD_AT_KEY, &at)
        .await
        .map_err(internal)?;
    repo::settings::set(&mut *tx, LAST_SEQ_KEY, &seq)
        .await
        .map_err(internal)?;
    repo::settings::set(&mut *tx, CHAIN_KEY, &chain.id)
        .await
        .map_err(internal)?;
    repo::settings::set(&mut *tx, KEY_ID_KEY, &chain.key_id)
        .await
        .map_err(internal)?;
    repo::settings::delete(&mut *tx, STALE_NOTIFIED_KEY)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(())
}

/// Step 8: retention. Only reading the settings is an error; a failure
/// of retention itself is logged and retried next time.
pub(super) async fn apply_retention(
    run: &Run<'_, '_>,
    counts: &mut RunCounts,
) -> Result<(), BackupError> {
    let keep = super::settings(run.parts.db).await.map_err(internal)?.keep;
    match retention::apply(run.parts, run.remote, run.destination, keep).await {
        Ok((removed, freed)) => {
            counts.removed = i64::from(removed);
            counts.freed_bytes = i64::try_from(freed).unwrap_or(i64::MAX);
        }
        Err(err) => tracing::warn!(error = %format!("{err:#}"), "backup retention failed"),
    }
    Ok(())
}
