//! The restore check (spec "Restore check"): the newest backup's database
//! is downloaded and opened, and every pack its manifest names is confirmed
//! to be in the store with the recorded size. Packs are listed, not
//! downloaded.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;

use jiff::Timestamp;

use super::manifest::Manifest;
use super::work::{CatchUnwind, Unfinished, blocking, file_work, internal, remove_work, take_turn};
use super::{BackupError, BackupParts, Destination, LAST_CHECK_AT_KEY, LAST_CHECK_OK_KEY, crypt};
use crate::repo;
use crate::repo::backups::{ObjectRow, RunCounts};
use crate::services::remote::Remote;

/// How a restore check ended. A failed check is `ok: false` with a `code`;
/// the caller raises the notification (Task 10's `notify_check`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckOutcome {
    pub run_id: i64,
    /// The stamp of the backup checked.
    pub stamp: String,
    pub ok: bool,
    pub code: Option<&'static str>,
    /// Posts in the downloaded database.
    pub posts: i64,
}

/// Check the newest backup of the active destination through `remote`.
/// A check cut off by the network (`code: network`) is recorded in the
/// history but does not count as the week's check.
///
/// `Err(Busy)` when a backup or cleanup holds the turn and
/// `Err(NotConfigured)` without a destination or without a backup yet; both
/// leave no run row. Every other failure is `Ok` with `ok: false`. The
/// working folder `tmp/backup/check` is emptied on every exit path.
pub async fn check(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    now: Timestamp,
) -> Result<CheckOutcome, BackupError> {
    let db = parts.db;
    let destination = super::active(parts)
        .await
        .map_err(internal)?
        .ok_or(BackupError::NotConfigured)?;
    let manifests = repo::backups::manifests(&db.read, destination.code())
        .await
        .map_err(internal)?;
    let newest = manifests.last().ok_or(BackupError::NotConfigured)?.clone();
    let run_id = take_turn(db, "restore_check", destination.code(), None).await?;
    let work = parts.cfg.backup_tmp_dir().join("check");
    let mut guard = Unfinished {
        db: db.clone(),
        run_id,
        work: work.clone(),
        armed: true,
        status: "interrupted",
        error: None,
    };

    let result = CatchUnwind(Box::pin(steps(
        parts,
        remote,
        destination,
        newest.clone(),
        &work,
    )))
    .await
    .unwrap_or_else(|_| {
        tracing::error!(run_id, "restore check panicked");
        Err(BackupError::Io(
            "the restore check stopped on an internal error".into(),
        ))
    });

    let clean = work.clone();
    match tokio::task::spawn_blocking(move || remove_work(&clean)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::warn!(%err, "cannot empty the restore check folder"),
        Err(err) => tracing::warn!(%err, "cannot empty the restore check folder"),
    }

    let (status, code, posts) = match &result {
        Ok(posts) => ("success", None, *posts),
        Err(err) => {
            tracing::warn!(run_id, code = err.code(), error = %err, "restore check failed");
            ("failed", Some(err.code()), 0)
        }
    };
    let mut tx = db.write.begin().await.map_err(internal)?;
    repo::backups::finish_run(
        &mut *tx,
        run_id,
        status,
        &RunCounts::default(),
        Some(&newest.stamp),
        code,
    )
    .await
    .map_err(internal)?;
    // Cut off by the network, the backup was not checked: the check stays
    // due (the job raises no alert for it either).
    if code != Some(BackupError::Network.code()) {
        repo::settings::set(&mut *tx, LAST_CHECK_AT_KEY, &crate::db::timestamp(now))
            .await
            .map_err(internal)?;
        repo::settings::set(&mut *tx, LAST_CHECK_OK_KEY, &code.is_none())
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    guard.armed = false;
    parts.progress.store(0, Ordering::Relaxed);
    Ok(CheckOutcome {
        run_id,
        stamp: newest.stamp,
        ok: code.is_none(),
        code,
        posts,
    })
}

/// Download, open and verify; returns the posts in the snapshot.
async fn steps(
    parts: &BackupParts<'_>,
    remote: &dyn Remote,
    destination: Destination,
    newest: ObjectRow,
    work: &Path,
) -> Result<i64, BackupError> {
    let passphrase = match &parts.cfg.backup.passphrase {
        Some(secret) => Some(
            std::str::from_utf8(secret.expose())
                .map_err(|_| BackupError::Passphrase)?
                .to_string(),
        ),
        None => None,
    };
    remove_work(work)?;
    std::fs::create_dir_all(work)?;

    // The manifest.
    let sealed = work.join("manifest.sealed");
    let json = work.join("manifest.json");
    blocking(|| remote.get(&newest.name, newest.remote_id.as_deref(), &sealed))?;
    let (src, dst, pass) = (sealed.clone(), json.clone(), passphrase.clone());
    file_work(move || crypt::open_file(&src, &dst, true, pass.as_deref())).await?;
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(&json)?)
        .map_err(|e| BackupError::Integrity(format!("the manifest is damaged: {e}")))?;

    // The snapshot.
    let snapshots = repo::backups::objects_of_kind(&parts.db.read, destination.code(), "snapshot")
        .await
        .map_err(internal)?;
    let id = snapshots
        .iter()
        .find(|o| o.name == manifest.snapshot.name)
        .and_then(|o| o.remote_id.clone());
    let sealed = work.join("snapshot.sealed");
    let db_file = work.join("snapshot.db");
    blocking(|| remote.get(&manifest.snapshot.name, id.as_deref(), &sealed))?;
    let (src, dst, pass) = (sealed, db_file.clone(), passphrase);
    file_work(move || crypt::open_file(&src, &dst, true, pass.as_deref())).await?;
    let posts = inspect(&db_file).await?;

    // Every pack the manifest needs is in the store at its recorded size.
    let listed: HashMap<String, u64> = blocking(|| remote.list("packs/"))?
        .into_iter()
        .map(|e| (e.name, e.size))
        .collect();
    let missing: Vec<&str> = manifest
        .packs
        .iter()
        .filter(|p| listed.get(&p.name) != Some(&p.size))
        .map(|p| p.name.as_str())
        .collect();
    if !missing.is_empty() {
        let packs = repo::backups::objects_of_kind(&parts.db.read, destination.code(), "pack")
            .await
            .map_err(internal)?;
        for pack in packs.iter().filter(|o| missing.contains(&o.name.as_str())) {
            repo::backups::clear_sent_files_for_pack(&parts.db.write, pack.id)
                .await
                .map_err(internal)?;
        }
        return Err(BackupError::PackMissing);
    }
    Ok(posts)
}

/// Open the downloaded snapshot read-only; `PRAGMA integrity_check` must
/// say `ok`, and its newest migration must be one this binary knows (a
/// newer schema could not be opened after a restore). Returns the number
/// of posts.
pub(super) async fn inspect(path: &Path) -> Result<i64, BackupError> {
    let info = repo::backups::inspect_snapshot(path)
        .await
        .map_err(|e| BackupError::Integrity(format!("the snapshot: {e:#}")))?;
    if info.integrity != ["ok"] {
        return Err(BackupError::Integrity(format!(
            "the snapshot: {}",
            info.integrity.join("; ")
        )));
    }
    let known = crate::db::MIGRATOR.iter().map(|m| m.version).max();
    if let (Some(schema), Some(known)) = (info.schema, known)
        && schema > known
    {
        return Err(BackupError::Integrity(format!(
            "the snapshot was made by a newer Featherpost (database migration {schema}, \
             this version knows up to {known}); restore it with that version or a later one"
        )));
    }
    Ok(info.posts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Secret;
    use crate::services::backup::manifest as mf;
    use crate::services::backup::run::RunKind;
    use crate::services::backup::test_support::Fixture;

    fn now() -> Timestamp {
        "2026-12-19T09:00:00Z".parse().unwrap()
    }

    async fn check_with(f: &Fixture, cfg: &crate::config::Config) -> CheckOutcome {
        let parts = BackupParts {
            cfg,
            ..f.state.backup_parts()
        };
        check(&parts, &f.remote, now()).await.unwrap()
    }

    async fn first_backup(f: &Fixture, cfg: &crate::config::Config) -> String {
        f.write("media/ab/1.jpg", b"one");
        let parts = BackupParts {
            cfg,
            ..f.state.backup_parts()
        };
        let at: Timestamp = "2026-12-12T09:00:00Z".parse().unwrap();
        match crate::services::backup::run::run(&parts, &f.remote, RunKind::Manual, None, at)
            .await
            .unwrap()
        {
            crate::services::backup::run::RunOutcome::Success { stamp, .. } => stamp,
            other => panic!("expected a success, got {other:?}"),
        }
    }

    fn tmp_empty(f: &Fixture) -> bool {
        !f.state.cfg.backup_tmp_dir().join("check").exists()
    }

    async fn setting<T: serde::de::DeserializeOwned>(f: &Fixture, key: &str) -> Option<T> {
        repo::settings::get(&f.state.db.read, key).await.unwrap()
    }

    #[tokio::test]
    async fn check_passes_on_good_backup() {
        let f = Fixture::new().await;
        let cfg = (*f.state.cfg).clone();
        for title in ["one", "two"] {
            sqlx::query("INSERT INTO posts (title) VALUES (?)")
                .bind(title)
                .execute(&f.state.db.write)
                .await
                .unwrap();
        }
        let stamp = first_backup(&f, &cfg).await;
        let source: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
            .fetch_one(&f.state.db.read)
            .await
            .unwrap();

        let out = check_with(&f, &cfg).await;
        assert!(out.ok, "{out:?}");
        assert_eq!(out.code, None);
        assert_eq!(out.stamp, stamp);
        assert_eq!(out.posts, source);
        assert_eq!(source, 2);
        assert!(tmp_empty(&f));

        let run = repo::backups::last_run(&f.state.db.read, "restore_check")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.status, "success");
        assert_eq!(run.stamp.as_deref(), Some(stamp.as_str()));
        assert_eq!(
            setting::<String>(&f, LAST_CHECK_AT_KEY).await.unwrap(),
            "2026-12-19T09:00:00.000Z"
        );
        assert_eq!(setting::<bool>(&f, LAST_CHECK_OK_KEY).await, Some(true));
        // Packs were listed, not downloaded.
        assert!(f.calls().iter().all(|c| !c.starts_with("get packs/")));
    }

    #[tokio::test]
    async fn check_fails_on_corrupt_snapshot() {
        let f = Fixture::new().await;
        let cfg = (*f.state.cfg).clone();
        let stamp = first_backup(&f, &cfg).await;
        let path = f
            .dir
            .path()
            .join("remote")
            .join(mf::snapshot_name(&stamp, false));
        let mut bytes = std::fs::read(&path).unwrap();
        let mid = bytes.len() / 2;
        for b in &mut bytes[mid..] {
            *b ^= 0xff;
        }
        std::fs::write(&path, bytes).unwrap();

        let out = check_with(&f, &cfg).await;
        assert!(!out.ok);
        assert_eq!(out.code, Some("integrity"));
        assert!(tmp_empty(&f));
        assert_eq!(setting::<bool>(&f, LAST_CHECK_OK_KEY).await, Some(false));
        let run = repo::backups::last_run(&f.state.db.read, "restore_check")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.status, "failed");
        assert_eq!(run.error.as_deref(), Some("integrity"));
    }

    #[tokio::test]
    async fn check_detects_missing_pack() {
        let f = Fixture::new().await;
        let cfg = (*f.state.cfg).clone();
        first_backup(&f, &cfg).await;
        assert_eq!(
            repo::backups::sent_files(&f.state.db.read)
                .await
                .unwrap()
                .len(),
            1
        );
        let pack = f.objects("pack").await.remove(0);
        std::fs::remove_file(f.dir.path().join("remote").join(&pack.name)).unwrap();

        let out = check_with(&f, &cfg).await;
        assert!(!out.ok);
        assert_eq!(out.code, Some("pack_missing"));
        // The next run re-sends those files.
        assert!(
            repo::backups::sent_files(&f.state.db.read)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(tmp_empty(&f));
    }

    #[tokio::test]
    async fn check_detects_wrong_pack_size() {
        let f = Fixture::new().await;
        let cfg = (*f.state.cfg).clone();
        first_backup(&f, &cfg).await;
        let pack = f.objects("pack").await.remove(0);
        std::fs::write(f.dir.path().join("remote").join(&pack.name), b"short").unwrap();
        let out = check_with(&f, &cfg).await;
        assert_eq!(out.code, Some("pack_missing"));
    }

    #[tokio::test]
    async fn check_reports_passphrase_error() {
        let f = Fixture::new().await;
        let mut cfg = (*f.state.cfg).clone();
        cfg.backup.passphrase = Some(Secret::new("a passphrase of words"));
        first_backup(&f, &cfg).await;

        cfg.backup.passphrase = Some(Secret::new("another passphrase here"));
        let out = check_with(&f, &cfg).await;
        assert!(!out.ok);
        assert_eq!(out.code, Some("passphrase"));
        assert!(tmp_empty(&f));

        cfg.backup.passphrase = None;
        assert_eq!(check_with(&f, &cfg).await.code, Some("passphrase"));
    }

    #[tokio::test]
    async fn check_without_backup_is_not_configured_and_writes_nothing() {
        let f = Fixture::new().await;
        let err = check(&f.state.backup_parts(), &f.remote, now())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "not_configured");
        assert!(
            repo::backups::last_run(&f.state.db.read, "restore_check")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(setting::<String>(&f, LAST_CHECK_AT_KEY).await, None);
    }

    #[tokio::test]
    async fn check_reports_network_and_frees_the_turn() {
        let f = Fixture::new().await;
        let cfg = (*f.state.cfg).clone();
        first_backup(&f, &cfg).await;
        *f.remote.fail_on.lock().unwrap() = Some(("get manifests/".into(), BackupError::Network));
        let out = check_with(&f, &cfg).await;
        assert_eq!(out.code, Some("network"));
        let run = repo::backups::last_run(&f.state.db.read, "restore_check")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.error.as_deref(), Some("network"));
        // Not counted as a check: the next one is still due.
        assert_eq!(setting::<String>(&f, LAST_CHECK_AT_KEY).await, None);
        assert_eq!(setting::<bool>(&f, LAST_CHECK_OK_KEY).await, None);
        // The turn is free again.
        assert!(check_with(&f, &cfg).await.ok);
    }
}
