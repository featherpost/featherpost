//! One backup run (spec "The run", steps 1 to 9): the turn with cleanup
//! and the end of the run row. The steps themselves (the chain, the skip
//! test, the snapshot, the packs, the upload) are in `run_steps.rs`; the
//! manifest, the bookkeeping and retention in `run_finish.rs`.

use std::sync::atomic::Ordering;

use jiff::Timestamp;

use super::run_steps::{Done, steps};
use super::work::{CatchUnwind, Unfinished, internal, remove_work, take_turn};
use super::{BackupError, BackupParts, Destination, crypt};
use crate::db::Db;
use crate::repo;
use crate::repo::backups::RunCounts;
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::app::AppState;
    use crate::config::{Config, Secret};
    use crate::services::backup::test_support::{AFTER_WALK, BEFORE_SNAPSHOT, FAKE_FREE, Fixture};
    use crate::services::backup::work::DISK_MARGIN;
    use crate::services::backup::{LAST_SUCCESS_AT_KEY, manifest};
    use crate::services::remote::test_support::FsRemote;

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
