//! Retention (spec "The run", step 8): keep the newest backups, delete the
//! older ones and the packs no kept backup needs, with the hold rule for
//! manifests that could not be read.

use std::collections::HashSet;

use super::{BackupError, BackupParts, Destination};
use crate::repo;
use crate::repo::backups::ObjectRow;
use crate::services::remote::Remote;

/// Delete `obj` from the remote, then forget it (a pack's sent files go
/// with it). `false` when the remote refused: the row stays and the next
/// success tries again.
async fn remove(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    obj: &ObjectRow,
) -> anyhow::Result<bool> {
    let deleted: Result<(), BackupError> =
        super::work::blocking(|| remote.delete(&obj.name, obj.remote_id.as_deref()));
    if let Err(err) = deleted {
        tracing::warn!(name = %obj.name, code = err.code(), error = %err,
            "cannot delete an old backup object; retried after the next backup");
        return Ok(false);
    }
    let mut tx = parts.db.write.begin().await?;
    if obj.kind == "pack" {
        repo::backups::clear_sent_files_for_pack(&mut *tx, obj.id).await?;
    }
    repo::backups::delete_object(&mut *tx, obj.id).await?;
    tx.commit().await?;
    Ok(true)
}

fn size(obj: &ObjectRow) -> u64 {
    u64::try_from(obj.size).unwrap_or(0)
}

/// Keep the newest `keep` backups of `destination` (unreadable manifests
/// count) and delete the rest: each older backup's manifest, then its
/// snapshot; then the packs no kept manifest references, and snapshots
/// and packs left by failed runs. While an unreadable manifest is kept,
/// only packs that a removed manifest referenced and no kept one does are
/// deleted. Returns the backups removed and the bytes freed.
///
/// Called by a run after its own manifest is recorded: nothing newer than
/// the newest manifest is touched, so an object still being written is
/// never deleted.
pub async fn apply(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    destination: Destination,
    keep: u16,
) -> anyhow::Result<(u32, u64)> {
    let dest = destination.code();
    let read = &parts.db.read;
    let manifests = repo::backups::manifests(read, dest).await?;
    let Some(newest) = manifests.last().map(|m| m.stamp.clone()) else {
        return Ok((0, 0));
    };
    let old_count = manifests.len().saturating_sub(usize::from(keep));
    let snapshots = repo::backups::objects_of_kind(read, dest, "snapshot").await?;

    let mut removed = 0u32;
    let mut freed = 0u64;
    let mut released: HashSet<i64> = HashSet::new();
    for manifest in &manifests[..old_count] {
        let links = repo::backups::manifest_pack_ids(read, manifest.id).await?;
        // Manifest first: a backup with a manifest is always complete.
        if !remove(parts, remote, manifest).await? {
            continue;
        }
        released.extend(links);
        removed += 1;
        freed += size(manifest);
        for snapshot in snapshots.iter().filter(|s| s.stamp == manifest.stamp) {
            if remove(parts, remote, snapshot).await? {
                freed += size(snapshot);
            }
        }
    }

    let kept = repo::backups::manifests(read, dest).await?;
    let kept_stamps: HashSet<&str> = kept.iter().map(|m| m.stamp.as_str()).collect();
    // Snapshots without a manifest: failed runs, or a manifest removed
    // above whose snapshot could not be deleted then.
    for snapshot in repo::backups::objects_of_kind(read, dest, "snapshot").await? {
        if snapshot.stamp <= newest
            && !kept_stamps.contains(snapshot.stamp.as_str())
            && remove(parts, remote, &snapshot).await?
        {
            freed += size(&snapshot);
        }
    }

    let kept_ids: Vec<i64> = kept.iter().map(|m| m.id).collect();
    let hold = kept.iter().any(|m| m.unreadable);
    for pack in repo::backups::unreferenced_packs(read, dest, &kept_ids).await? {
        if pack.stamp > newest {
            continue;
        }
        // Hold rule: an unreadable kept manifest may need any pack whose
        // use cannot be proved away.
        if hold && !released.contains(&pack.id) {
            continue;
        }
        if remove(parts, remote, &pack).await? {
            freed += size(&pack);
        }
    }
    Ok((removed, freed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::backups::NewObject;
    use crate::services::backup::Destination;
    use crate::services::backup::run::{RunKind, RunOutcome, place_prefix};
    use crate::services::backup::test_support::Fixture;

    fn stamp_of(outcome: &RunOutcome) -> String {
        match outcome {
            RunOutcome::Success { stamp, .. } => stamp.clone(),
            other => panic!("expected a success, got {other:?}"),
        }
    }

    fn base_files(f: &Fixture) {
        f.write("media/ab/1.jpg", b"one");
        f.write("media/ab/2.jpg", b"two two");
        f.write("pages/1/v1/index.html", b"<p>page</p>");
    }

    async fn runs(f: &Fixture, hours: std::ops::Range<i64>) -> Vec<String> {
        let mut stamps = Vec::new();
        for h in hours {
            stamps.push(stamp_of(&f.run(RunKind::Manual, h).await));
        }
        stamps
    }

    async fn stamps(f: &Fixture, kind: &str) -> Vec<String> {
        f.objects(kind).await.into_iter().map(|o| o.stamp).collect()
    }

    #[tokio::test]
    async fn retention_keeps_newest_n() {
        let f = Fixture::new().await;
        base_files(&f);
        let all = runs(&f, 0..10).await;
        assert_eq!(f.objects("manifest").await.len(), 10);

        let parts = f.state.backup_parts();
        let before = f.calls().len();
        let (removed, freed) = apply(&parts, &f.remote, Destination::S3, 7).await.unwrap();
        assert_eq!(removed, 3);
        assert!(freed > 0);
        assert_eq!(stamps(&f, "manifest").await, all[3..]);
        assert_eq!(stamps(&f, "snapshot").await, all[3..]);
        assert_eq!(f.remote_names("manifests/").len(), 7);
        assert_eq!(f.remote_names("snapshots/").len(), 7);
        // The first run's pack holds files every kept backup lists.
        assert_eq!(f.remote_names("packs/").len(), 1);
        // Manifest first, then its snapshot.
        let deletes: Vec<String> = f.calls()[before..]
            .iter()
            .filter(|c| c.starts_with("delete"))
            .cloned()
            .collect();
        assert_eq!(deletes.len(), 6);
        assert!(deletes[0].starts_with(&format!("delete manifests/{}", all[0])));
        assert!(deletes[1].starts_with(&format!("delete snapshots/{}", all[0])));

        // Nothing more to do.
        assert_eq!(
            apply(&parts, &f.remote, Destination::S3, 7).await.unwrap(),
            (0, 0)
        );
    }

    #[tokio::test]
    async fn retention_runs_after_each_success() {
        let f = Fixture::new().await;
        base_files(&f);
        f.set_keep(7).await;
        runs(&f, 0..9).await;
        assert_eq!(f.objects("manifest").await.len(), 7);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.removed, 1);
        assert!(run.freed_bytes > 0);
    }

    #[tokio::test]
    async fn retention_keeps_packs_shared_with_kept_backups() {
        let f = Fixture::new().await;
        base_files(&f);
        f.set_keep(90).await;
        // Run 1 sends the base files; run k adds file k and removes file
        // k - 1, so pack k is needed by backup k only.
        let mut all = runs(&f, 0..1).await;
        for k in 2..=90 {
            f.write(&format!("media/x/{k}.jpg"), format!("file {k}").as_bytes());
            if k > 2 {
                f.remove(&format!("media/x/{}.jpg", k - 1));
            }
            all.push(stamp_of(&f.run(RunKind::Manual, k).await));
        }
        assert_eq!(f.objects("manifest").await.len(), 90);
        assert_eq!(f.objects("pack").await.len(), 90);

        f.set_keep(7).await;
        let parts = f.state.backup_parts();
        let (removed, _) = apply(&parts, &f.remote, Destination::S3, 7).await.unwrap();
        assert_eq!(removed, 83);
        assert_eq!(stamps(&f, "manifest").await, all[83..]);
        assert_eq!(stamps(&f, "snapshot").await, all[83..]);
        let mut kept = vec![all[0].clone()];
        kept.extend_from_slice(&all[83..]);
        assert_eq!(stamps(&f, "pack").await, kept);
        let names: Vec<String> = f
            .remote_names("packs/")
            .into_iter()
            .map(|n| n["packs/".len().."packs/".len() + 16].to_string())
            .collect();
        assert_eq!(names, kept);
        // The kept backups still restore: every pack they name is there.
        let m = f.manifest(&all[89], None);
        assert_eq!(m.files.len(), 4);
        for p in &m.packs {
            assert!(f.remote_names(&p.name).len() == 1, "{} is gone", p.name);
        }
    }

    #[tokio::test]
    async fn retention_removes_failed_run_orphan_packs() {
        let f = Fixture::new().await;
        base_files(&f);
        runs(&f, 0..1).await;
        f.write("media/ef/5.jpg", b"five");
        *f.remote.fail_on.lock().unwrap() = Some(("put manifests/".into(), BackupError::Network));
        let failed = f.run(RunKind::Manual, 1).await;
        assert!(matches!(failed, RunOutcome::Failed { .. }), "{failed:?}");
        let orphan = f.objects("pack").await[1].clone();
        assert!(f.remote_names(&orphan.name).len() == 1);

        let stamp = stamp_of(&f.run(RunKind::Manual, 2).await);
        // The file is sent again by the next success, and the failed run's
        // pack and snapshot are gone.
        let packs = stamps(&f, "pack").await;
        assert_eq!(packs.len(), 2);
        assert_eq!(packs[1], stamp);
        assert!(f.remote_names(&orphan.name).is_empty());
        assert_eq!(f.objects("snapshot").await.len(), 2);
        assert_eq!(f.remote_names("snapshots/").len(), 2);
    }

    #[tokio::test]
    async fn retention_hold_rule_for_unreadable() {
        let f = Fixture::new().await;
        base_files(&f);
        f.set_keep(7).await;
        let place = place_prefix(Destination::S3, &f.remote);
        // An unreadable manifest from an older chain, as a restore records it.
        let mut conn = f.state.db.write.acquire().await.unwrap();
        repo::backups::insert_object(
            &mut conn,
            &NewObject {
                destination: "s3".into(),
                chain: format!("{}0123456789abcdef:20200101T000000Z", place),
                kind: "manifest".into(),
                name: "manifests/20200101T000000Z.json.gz.age".into(),
                remote_id: None,
                stamp: "20200101T000000Z".into(),
                size: 10,
                sha256: "00".into(),
                unreadable: true,
            },
        )
        .await
        .unwrap();
        drop(conn);

        runs(&f, 0..1).await;
        f.write("media/ef/5.jpg", b"five");
        *f.remote.fail_on.lock().unwrap() = Some(("put manifests/".into(), BackupError::Network));
        f.run(RunKind::Manual, 1).await;
        let orphan = f.objects("pack").await[1].clone();

        // Manifests: unreadable + 6 readable → all kept, so the orphan pack
        // stays.
        runs(&f, 2..7).await;
        assert_eq!(f.objects("manifest").await.len(), 7);
        assert!(f.objects("manifest").await[0].unreadable);
        assert!(f.remote_names(&orphan.name).len() == 1);
        assert!(f.objects("pack").await.iter().any(|p| p.id == orphan.id));

        // One more: the unreadable manifest ages out and the pack goes.
        runs(&f, 7..8).await;
        let manifests = f.objects("manifest").await;
        assert_eq!(manifests.len(), 7);
        assert!(manifests.iter().all(|m| !m.unreadable));
        assert!(f.remote_names(&orphan.name).is_empty());
        assert!(!f.objects("pack").await.iter().any(|p| p.id == orphan.id));
    }

    #[tokio::test]
    async fn retention_hold_rule_deletes_released_packs_only() {
        let f = Fixture::new().await;
        base_files(&f);
        f.set_keep(7).await;
        let place = place_prefix(Destination::S3, &f.remote);
        // An unreadable manifest that stays kept (newest stamp).
        let mut conn = f.state.db.write.acquire().await.unwrap();
        repo::backups::insert_object(
            &mut conn,
            &NewObject {
                destination: "s3".into(),
                chain: format!("{}0123456789abcdef:20991231T000000Z", place),
                kind: "manifest".into(),
                name: "manifests/20991231T000000Z.json.gz.age".into(),
                remote_id: None,
                stamp: "20991231T000000Z".into(),
                size: 10,
                sha256: "00".into(),
                unreadable: true,
            },
        )
        .await
        .unwrap();
        drop(conn);

        let base = runs(&f, 0..1).await;
        // Run 1 sends A, run 2 no longer has it: pack 1 is needed by
        // backup 1 only.
        f.write("media/x/a.jpg", b"a");
        let with_a = runs(&f, 1..2).await;
        f.remove("media/x/a.jpg");
        runs(&f, 2..3).await;
        // A failed run leaves an orphan pack.
        f.write("media/x/b.jpg", b"b");
        *f.remote.fail_on.lock().unwrap() = Some(("put manifests/".into(), BackupError::Network));
        f.run(RunKind::Manual, 3).await;
        let orphan = f.objects("pack").await.last().unwrap().clone();
        runs(&f, 4..9).await;

        // Backups 0 and 1 aged out. Pack 1 was released by backup 1 and no
        // kept backup needs it: deleted despite the hold. The orphan pack
        // is held; pack 0 is needed by every kept backup.
        let manifests = stamps(&f, "manifest").await;
        assert_eq!(manifests.len(), 7);
        assert!(!manifests.contains(&base[0]) && !manifests.contains(&with_a[0]));
        let packs = stamps(&f, "pack").await;
        assert!(!packs.contains(&with_a[0]), "released pack kept: {packs:?}");
        assert!(packs.contains(&base[0]));
        assert!(packs.contains(&orphan.stamp));
        assert!(f.remote_names(&format!("packs/{}", with_a[0])).is_empty());
        assert_eq!(f.remote_names(&orphan.name).len(), 1);
        // Every pack a kept readable backup names is still there.
        for m in f.objects("manifest").await.iter().filter(|m| !m.unreadable) {
            for p in &f.manifest(&m.stamp, None).packs {
                assert_eq!(f.remote_names(&p.name).len(), 1, "{} is gone", p.name);
            }
        }
    }

    #[tokio::test]
    async fn retention_retries_failed_delete() {
        let f = Fixture::new().await;
        base_files(&f);
        f.set_keep(7).await;
        let all = runs(&f, 0..7).await;
        *f.remote.fail_on.lock().unwrap() = Some((
            "delete manifests/".into(),
            BackupError::Remote("refused".into()),
        ));
        runs(&f, 7..8).await;
        // The delete failed: the row and the object stay, and its snapshot
        // too (manifest first).
        assert_eq!(stamps(&f, "manifest").await[0], all[0]);
        assert_eq!(stamps(&f, "snapshot").await[0], all[0]);
        assert_eq!(f.remote_names(&format!("manifests/{}", all[0])).len(), 1);
        let run = repo::backups::last_success(&f.state.db.read)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.removed, 0);

        runs(&f, 8..9).await;
        assert_eq!(stamps(&f, "manifest").await[0], all[2]);
        assert_eq!(stamps(&f, "snapshot").await[0], all[2]);
        assert!(f.remote_names(&format!("manifests/{}", all[0])).is_empty());
        assert!(f.remote_names(&format!("snapshots/{}", all[0])).is_empty());
    }
}
