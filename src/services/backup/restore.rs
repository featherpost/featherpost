//! `fpost restore` (spec "`fpost restore`"): list the backups at a
//! destination, check one, or restore one into the data folder and rebuild
//! the local backup state from the remote.
//!
//! A restore never deletes. Data already in the data folder is refused, or
//! with `--force` moved into `pre-restore-<stamp>/` by rename. Every pack is
//! downloaded, hashed and extracted into `tmp/restore/staging/` first, and
//! the snapshot is decrypted into `<db>.restoring` and checked; only then is
//! anything moved into place, the database last. A failure before that
//! leaves the data folder as it was.

//!
//! The parts live in sibling files: `restore_fetch` reads the backup at the
//! destination, `restore_data` handles the data folder (its lock, moving
//! aside, placing), `restore_state` rebuilds the local backup state.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use jiff::Timestamp;

use super::manifest::{self, Manifest};
use super::restore_data::{
    after_move_error, aside_dir, db_side_file, file_name, in_the_way, lock_for_restore,
    on_another_device, place, refusal,
};
use super::restore_fetch::{
    Scratch, fetch_packs, fetch_snapshot, inspect, listing_of, manifests, pick, read_manifest,
    validate, with_suffix,
};
use super::restore_state::{forget_after_file, forget_chain, rebuild_state};
use super::work::blocking;
use super::{BackupError, Destination};
use crate::config::Config;
use crate::services::remote::Remote;

/// What `fpost restore` was asked to do.
#[derive(Clone, Debug)]
pub struct RestoreOptions {
    pub list: bool,
    /// The stamp of the backup to use; the newest when `None`.
    pub snapshot: Option<String>,
    pub check: bool,
    pub force: bool,
    /// Where the backups are (`--from`, or S3 when configured, else Drive).
    /// Not used when `from_file`.
    pub destination: Destination,
    /// The backup is a downloaded copy (`--file`), not at a destination:
    /// after the restore the backup chain is forgotten instead of rebuilt.
    pub from_file: bool,
}

/// One backup at the destination, as `--list` prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedBackup {
    pub stamp: String,
    pub encrypted: bool,
    /// Whether its manifest could be read (with the passphrase given).
    pub readable: bool,
    /// Bytes a restore downloads: the snapshot and every pack it needs when
    /// readable; the snapshot and the manifest only otherwise.
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreReport {
    Listed(Vec<ListedBackup>),
    Checked {
        stamp: String,
        posts: i64,
        files: usize,
    },
    Restored {
        stamp: String,
        posts: i64,
        files: usize,
        /// The files and the database.
        bytes: u64,
        /// The `pre-restore-<stamp>/` folder, when `--force` moved data aside.
        moved_to: Option<PathBuf>,
    },
}

/// A file being written; removed when dropped unless disarmed.
struct Partial {
    path: PathBuf,
    armed: bool,
}

impl Drop for Partial {
    fn drop(&mut self) {
        if self.armed {
            // Cleanup only: a file already gone, or one left behind, changes no result here.
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// List the backups at the destination, oldest first. Encrypted manifests
/// are read when `passphrase` is given; nothing is written in the data
/// folder except a temporary folder under `tmp/` (see
/// [`Scratch::for_check`]), removed afterwards.
pub fn list(
    cfg: &Config,
    remote: &dyn Remote,
    passphrase: Option<&str>,
) -> Result<Vec<ListedBackup>, BackupError> {
    let listing = remote.list("")?;
    let sizes: HashMap<&str, u64> = listing.iter().map(|e| (e.name.as_str(), e.size)).collect();
    let scratch = Scratch::for_check(cfg, "list")?;
    let mut out = Vec::new();
    for (stamp, entry) in manifests(&listing) {
        let encrypted = entry.name.ends_with(".age");
        let snapshot = manifest::snapshot_name(stamp, encrypted);
        let fallback = sizes.get(snapshot.as_str()).copied().unwrap_or(0) + entry.size;
        let (readable, size) = if encrypted && passphrase.is_none() {
            (false, fallback)
        } else {
            match read_manifest(remote, entry, scratch.path(), passphrase) {
                Ok(m) => (
                    true,
                    m.snapshot.size + m.packs.iter().map(|p| p.size).sum::<u64>(),
                ),
                Err(BackupError::Passphrase | BackupError::Integrity(_)) => (false, fallback),
                Err(err) => return Err(err),
            }
        };
        out.push(ListedBackup {
            stamp: stamp.to_string(),
            encrypted,
            readable,
            size,
        });
    }
    Ok(out)
}

/// `fpost restore`: list (`opts.list`), check (`opts.check`, which writes
/// nothing in the data folder but its temporary folder under `tmp/`) or
/// restore a backup, then rebuild the local backup state. See the module documentation for the order of the steps.
pub async fn restore(
    cfg: &Config,
    remote: &dyn Remote,
    passphrase: Option<&str>,
    opts: &RestoreOptions,
) -> Result<RestoreReport, BackupError> {
    if opts.list {
        return blocking(|| list(cfg, remote, passphrase)).map(RestoreReport::Listed);
    }
    if opts.check {
        return check(cfg, remote, passphrase, opts).await;
    }
    restore_into(cfg, remote, passphrase, opts).await
}

/// `--check`: every pack downloaded and hashed as it streams (no pack file
/// is kept), the snapshot downloaded, decrypted and opened in a temporary
/// folder (see [`Scratch::for_check`]) that is removed afterwards.
async fn check(
    cfg: &Config,
    remote: &dyn Remote,
    passphrase: Option<&str>,
    opts: &RestoreOptions,
) -> Result<RestoreReport, BackupError> {
    let scratch = Scratch::for_check(cfg, "check")?;
    let work = scratch.path();
    let db_file = work.join("snapshot.db");
    let m = blocking(|| -> Result<Manifest, BackupError> {
        let listing = listing_of(remote)?;
        let entry = pick(listing.values(), opts.snapshot.as_deref())?;
        let m = read_manifest(remote, &entry, work, passphrase)?;
        validate(&m)?;
        fetch_packs(remote, &listing, &m, work, None, passphrase)?;
        fetch_snapshot(remote, &listing, &m, work, &db_file, passphrase)?;
        Ok(m)
    })?;
    let posts = inspect(&db_file, &m).await?;
    Ok(RestoreReport::Checked {
        stamp: m.stamp,
        posts,
        files: m.files.len(),
    })
}

async fn restore_into(
    cfg: &Config,
    remote: &dyn Remote,
    passphrase: Option<&str>,
    opts: &RestoreOptions,
) -> Result<RestoreReport, BackupError> {
    // Held until the function returns, the state rebuild included.
    let _lock = lock_for_restore(&cfg.data_dir)?;
    let in_way = in_the_way(cfg)?;
    if !opts.force {
        refusal(&in_way)?;
    }
    // Checked before anything is downloaded: a rename to another file
    // system fails half-way through the moves.
    if let Some(path) = on_another_device(&in_way, &cfg.data_dir)? {
        return Err(BackupError::Io(format!(
            "{} is on another disk than {}, so it cannot be moved aside; \
             move it away (or put DATABASE_PATH inside DATA_DIR) and restore again",
            path.display(),
            cfg.data_dir.display()
        )));
    }

    let scratch = Scratch::at(cfg.tmp_dir().join("restore"))?;
    let work = scratch.path();
    let staging = work.join("staging");
    let restoring = with_suffix(&cfg.database_path, ".restoring");
    let mut partial = Partial {
        path: restoring.clone(),
        armed: true,
    };
    let (m, files) = blocking(|| {
        let listing = listing_of(remote)?;
        let entry = pick(listing.values(), opts.snapshot.as_deref())?;
        let m = read_manifest(remote, &entry, work, passphrase)?;
        validate(&m)?;
        fs::create_dir_all(&staging)?;
        let files = fetch_packs(remote, &listing, &m, work, Some(&staging), passphrase)?;
        // The database last, next to its final place.
        if let Some(parent) = restoring.parent() {
            fs::create_dir_all(parent)?;
        }
        fetch_snapshot(remote, &listing, &m, work, &restoring, passphrase)?;
        Ok::<_, BackupError>((m, files))
    })?;
    let posts = inspect(&restoring, &m).await?;

    // Everything passed: the old data aside, the new files in, the
    // database last.
    let moved_to = if in_way.is_empty() {
        None
    } else {
        Some(aside_dir(&cfg.data_dir, Timestamp::now())?)
    };
    let mut moved: Vec<String> = Vec::new();
    let mut swap = || -> Result<(), BackupError> {
        if let Some(dir) = &moved_to {
            for (i, path) in in_way.iter().enumerate() {
                fail_point(&format!("move:{i}"))?;
                let name = file_name(path);
                fs::rename(path, dir.join(&name)).map_err(|err| {
                    BackupError::Io(format!("cannot move {}: {err}", path.display()))
                })?;
                moved.push(name);
            }
        }
        fail_point("place")?;
        place(&staging, &cfg.data_dir)?;
        if let Some(side) = db_side_file(&cfg.database_path) {
            return Err(BackupError::Io(format!(
                "{} is next to the database path; move it away and restore again",
                side.display()
            )));
        }
        fs::rename(&restoring, &cfg.database_path)?;
        Ok(())
    };
    if let Err(err) = swap() {
        return Err(match &moved_to {
            Some(dir) => after_move_error(dir, &cfg.data_dir, &moved, &err),
            None => err,
        });
    }
    partial.armed = false;
    drop(scratch);
    let bytes =
        m.files.iter().map(|f| f.size).sum::<u64>() + fs::metadata(&cfg.database_path)?.len();

    let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
        .await
        .map_err(|err| {
            BackupError::Io(format!(
                "the database was restored but cannot be opened: {err:#}"
            ))
        })?;
    if opts.from_file {
        let forgotten = forget_after_file(&db, remote, &m).await;
        db.close().await;
        if let Err(err) = forgotten {
            tracing::warn!(error = %format!("{err:#}"), "cannot forget the backup chain");
            return Err(BackupError::Io(format!(
                "the blog was restored from {}, but its backup chain could not be reset ({err:#}); \
                 the next backup may not send every file",
                m.stamp
            )));
        }
        return Ok(RestoreReport::Restored {
            stamp: m.stamp,
            posts,
            files: usize::try_from(files).unwrap_or(usize::MAX),
            bytes,
            moved_to,
        });
    }
    let rebuilt = rebuild_state(&db, remote, opts.destination, passphrase, &m).await;
    if let Err(err) = &rebuilt {
        // Without the records, the next backup must not trust the old ones:
        // it starts a new chain and sends every file again.
        if let Err(reset) = forget_chain(&db, opts.destination).await {
            tracing::error!(error = %format!("{reset:#}"), "cannot reset the backup chain");
        }
        tracing::warn!(error = %format!("{err:#}"), "cannot rebuild the backup records");
    }
    db.close().await;
    if let Err(err) = rebuilt {
        return Err(BackupError::Io(format!(
            "the blog was restored from {}, but the backup records could not be rebuilt ({err:#}); the next backup starts a new chain",
            m.stamp
        )));
    }
    Ok(RestoreReport::Restored {
        stamp: m.stamp,
        posts,
        files: usize::try_from(files).unwrap_or(usize::MAX),
        bytes,
        moved_to,
    })
}

/// A failure injected by a test at a named step of the final moves.
fn fail_point(at: &str) -> Result<(), BackupError> {
    #[cfg(test)]
    if tests::FAIL_AT.with(|c| c.borrow().as_deref() == Some(at)) {
        return Err(BackupError::Io(format!("injected failure at {at}")));
    }
    // Used only by the test hook above.
    let _ = at;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::path::Path;

    use super::*;
    use crate::app::AppState;
    use crate::config::Secret;
    use crate::repo;
    use crate::services::backup::crypt;
    use crate::services::backup::manifest::{self as mf, walk};
    use crate::services::backup::run::{RunKind, RunOutcome, run};
    use crate::services::backup::test_support::{Fixture, S3_VARS};
    use crate::services::remote::test_support::FsRemote;

    const PASS: &str = "a passphrase of words";

    thread_local! {
        /// The step [`fail_point`] fails at.
        pub(super) static FAIL_AT: std::cell::RefCell<Option<String>> =
            const { std::cell::RefCell::new(None) };
    }

    fn success(outcome: &RunOutcome) -> String {
        match outcome {
            RunOutcome::Success { stamp, .. } => stamp.clone(),
            other => panic!("expected a success, got {other:?}"),
        }
    }

    /// The configuration of the new machine: data in `root/b`.
    fn cfg_b(root: &Path, passphrase: Option<&str>) -> Config {
        let data = root.join("b").to_string_lossy().into_owned();
        let pass = passphrase.map(str::to_string);
        Config::from_lookup(|key| match key {
            "DATA_DIR" => Some(data.clone()),
            "BACKUP_PASSPHRASE" => pass.clone(),
            _ => S3_VARS
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string()),
        })
        .unwrap()
    }

    fn opts() -> RestoreOptions {
        RestoreOptions {
            list: false,
            snapshot: None,
            check: false,
            force: false,
            destination: Destination::S3,
            from_file: false,
        }
    }

    fn remote_of(f: &Fixture) -> FsRemote {
        FsRemote::new(f.dir.path().join("remote"))
    }

    async fn add_posts(f: &Fixture, titles: &[&str]) {
        for title in titles {
            sqlx::query("INSERT INTO posts (title) VALUES (?)")
                .bind(title)
                .execute(&f.state.db.write)
                .await
                .unwrap();
        }
    }

    fn restoring(cfg: &Config) -> PathBuf {
        let mut name = cfg.database_path.clone().into_os_string();
        name.push(".restoring");
        PathBuf::from(name)
    }

    /// Nothing of a blog in the data folder: no database, no folders, no
    /// working files.
    fn assert_nothing_written(cfg: &Config) {
        assert!(!cfg.database_path.exists());
        assert!(!restoring(cfg).exists());
        for root in mf::ROOTS {
            assert!(!cfg.data_dir.join(root).exists(), "{root}");
        }
        assert!(!cfg.tmp_dir().join("restore").exists());
        assert!(!cfg.data_dir.join("secrets").exists());
    }

    /// A backup made by a newer Featherpost (a migration this binary does
    /// not know) is refused before anything is moved into place.
    #[tokio::test]
    async fn restore_refuses_a_newer_schema() {
        let f = Fixture::new().await;
        add_posts(&f, &["one"]).await;
        sqlx::query(
            "INSERT INTO _sqlx_migrations \
             (version, description, success, checksum, execution_time) \
             VALUES (99990101000000, 'from the future', 1, x'00', 0)",
        )
        .execute(&f.state.db.write)
        .await
        .unwrap();
        success(&f.run(RunKind::Manual, 0).await);

        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        let remote = remote_of(&f);
        for check in [true, false] {
            let options = RestoreOptions { check, ..opts() };
            let err = restore(&cfg, &remote, None, &options).await.unwrap_err();
            let BackupError::Integrity(text) = &err else {
                panic!("expected an integrity error, got {err:?}");
            };
            assert!(text.contains("newer Featherpost"), "{text}");
        }
        assert!(!cfg.database_path.exists());
        let left: Vec<String> = std::fs::read_dir(&cfg.data_dir)
            .map(|d| {
                d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with("pre-restore") || n == "media")
                    .collect()
            })
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
    }

    #[tokio::test]
    async fn restore_into_empty_dir_roundtrip() {
        let f = Fixture::new().await;
        add_posts(&f, &["one", "two"]).await;
        f.write("media/ab/1.jpg", b"one");
        f.write("pages/1/v1/index.html", b"<p>page</p>");
        f.write("themes/t/a.css", b"css");
        success(&f.run(RunKind::Manual, 0).await);
        f.write("media/cd/2.jpg", b"two two");
        let stamp = success(&f.run(RunKind::Manual, 1).await);

        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        let remote = remote_of(&f);
        let report = restore(&cfg, &remote, None, &opts()).await.unwrap();
        let RestoreReport::Restored {
            stamp: got,
            posts,
            files,
            bytes,
            moved_to,
        } = report
        else {
            panic!("expected a restore, got {report:?}");
        };
        assert_eq!(got, stamp);
        assert_eq!((posts, files, moved_to), (2, 4, None));
        let db_size = std::fs::metadata(&cfg.database_path).unwrap().len();
        assert_eq!(bytes, 3 + 11 + 3 + 7 + db_size);

        // Same files, same sizes, same mtimes.
        assert_eq!(
            walk(&f.state.cfg.data_dir).unwrap(),
            walk(&cfg.data_dir).unwrap()
        );
        assert_eq!(
            std::fs::read(cfg.data_dir.join("pages/1/v1/index.html")).unwrap(),
            b"<p>page</p>"
        );
        assert!(!cfg.tmp_dir().join("restore").exists());
        let mut left: Vec<String> = std::fs::read_dir(&cfg.data_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("restoring") || n.starts_with("pre-restore"))
            .collect();
        left.sort();
        assert!(left.is_empty(), "{left:?}");

        let info = repo::backups::inspect_snapshot(&cfg.database_path)
            .await
            .unwrap();
        assert_eq!((info.integrity, info.posts), (vec!["ok".to_string()], 2));

        let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        // Every remote object is known again, with its manifest links.
        let objects = |kind: &'static str| {
            let db = db.clone();
            async move {
                repo::backups::objects_of_kind(&db.read, "s3", kind)
                    .await
                    .unwrap()
            }
        };
        let manifests = objects("manifest").await;
        assert_eq!(manifests.len(), 2);
        assert!(manifests.iter().all(|m| !m.unreadable));
        assert_eq!(objects("snapshot").await.len(), 2);
        assert_eq!(objects("pack").await.len(), 2);
        let newest = manifests.last().unwrap();
        assert_eq!(
            repo::backups::manifest_pack_ids(&db.read, newest.id)
                .await
                .unwrap()
                .len(),
            2
        );
        let packs = objects("pack").await;
        let m = f.manifest(&stamp, None);
        for p in &packs {
            let listed = m.packs.iter().find(|r| r.name == p.name).unwrap();
            assert_eq!(p.sha256, listed.sha256);
        }
        assert_eq!(repo::backups::sent_files(&db.read).await.unwrap().len(), 4);
        // The run that made the snapshot is not left running.
        assert!(
            repo::backups::running_run(&db.read)
                .await
                .unwrap()
                .is_none()
        );
        let chain: String = repo::settings::get(&db.read, crate::services::backup::run::CHAIN_KEY)
            .await
            .unwrap()
            .unwrap();
        let place = crate::services::backup::run::place_prefix(Destination::S3, &remote_of(&f));
        assert!(chain.starts_with(&format!("{place}plain:")), "{chain}");

        // The restored blog continues the chain: nothing changed, so a
        // scheduled run skips, and a manual one sends no pack.
        let state = AppState::start(cfg.clone(), db).await.unwrap();
        let remote_b = remote_of(&f);
        let later: jiff::Timestamp = "2026-12-12T12:00:00Z".parse().unwrap();
        let parts = state.backup_parts();
        let outcome = run(&parts, &remote_b, RunKind::Scheduled, None, later)
            .await
            .unwrap();
        assert!(matches!(outcome, RunOutcome::Skipped { .. }), "{outcome:?}");
        success(
            &run(&parts, &remote_b, RunKind::Manual, None, later)
                .await
                .unwrap(),
        );
        let calls = remote_b.calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|c| !c.starts_with("put packs/")),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn restore_refuses_existing_db_without_force() {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        success(&f.run(RunKind::Manual, 0).await);
        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        std::fs::create_dir_all(cfg.data_dir.join("media")).unwrap();
        std::fs::write(&cfg.database_path, b"old db").unwrap();
        std::fs::write(cfg.data_dir.join("media/old.jpg"), b"old").unwrap();

        let err = restore(&cfg, &remote_of(&f), None, &opts())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("--force"), "{err}");
        assert_eq!(std::fs::read(&cfg.database_path).unwrap(), b"old db");
        assert!(cfg.data_dir.join("media/old.jpg").exists());
        assert!(!cfg.data_dir.join("media/ab").exists());
        assert!(!cfg.tmp_dir().join("restore").exists());
        // Nothing was downloaded.
        assert!(remote_of(&f).calls.lock().unwrap().is_empty());

        // Folders with files and no database are refused too.
        std::fs::remove_file(&cfg.database_path).unwrap();
        assert!(restore(&cfg, &remote_of(&f), None, &opts()).await.is_err());
        assert!(!cfg.database_path.exists());
    }

    #[tokio::test]
    async fn restore_force_moves_aside() {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        success(&f.run(RunKind::Manual, 0).await);
        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        for dir in ["media", "pages", "themes/t"] {
            std::fs::create_dir_all(cfg.data_dir.join(dir)).unwrap();
        }
        std::fs::write(&cfg.database_path, b"old db").unwrap();
        let mut wal = cfg.database_path.clone().into_os_string();
        wal.push("-wal");
        std::fs::write(&wal, b"old wal").unwrap();
        std::fs::write(cfg.data_dir.join("media/old.jpg"), b"old").unwrap();
        std::fs::write(cfg.data_dir.join("themes/t/x.css"), b"x").unwrap();
        // An empty folder is in the way but holds nothing.
        let options = RestoreOptions {
            force: true,
            ..opts()
        };
        let report = restore(&cfg, &remote_of(&f), None, &options).await.unwrap();
        let RestoreReport::Restored {
            moved_to: Some(aside),
            ..
        } = report
        else {
            panic!("expected data moved aside, got {report:?}");
        };
        assert_eq!(aside.parent().unwrap(), cfg.data_dir);
        let name = aside.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("pre-restore-"), "{name}");
        assert_eq!(
            std::fs::read(aside.join("featherpost.db")).unwrap(),
            b"old db"
        );
        assert_eq!(
            std::fs::read(aside.join("featherpost.db-wal")).unwrap(),
            b"old wal"
        );
        assert_eq!(std::fs::read(aside.join("media/old.jpg")).unwrap(), b"old");
        assert_eq!(std::fs::read(aside.join("themes/t/x.css")).unwrap(), b"x");
        assert!(!cfg.data_dir.join("media/old.jpg").exists());
        assert!(!cfg.data_dir.join("themes").exists());
        assert_eq!(
            std::fs::read(cfg.data_dir.join("media/ab/1.jpg")).unwrap(),
            b"one"
        );
        let info = repo::backups::inspect_snapshot(&cfg.database_path)
            .await
            .unwrap();
        assert_eq!(info.integrity, ["ok"]);
    }

    /// A `--force` restore over an old blog (db, -wal, media) whose final
    /// moves fail at `at`; returns the error text.
    async fn failing_force(at: &str) -> (tempfile::TempDir, Config, String) {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        success(&f.run(RunKind::Manual, 0).await);
        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        std::fs::create_dir_all(cfg.data_dir.join("media")).unwrap();
        std::fs::write(&cfg.database_path, b"old db").unwrap();
        std::fs::write(with_suffix(&cfg.database_path, "-wal"), b"old wal").unwrap();
        std::fs::write(cfg.data_dir.join("media/old.jpg"), b"old").unwrap();
        FAIL_AT.with(|c| *c.borrow_mut() = Some(at.to_string()));
        let options = RestoreOptions {
            force: true,
            ..opts()
        };
        let result = restore(&cfg, &remote_of(&f), None, &options).await;
        FAIL_AT.with(|c| *c.borrow_mut() = None);
        (b, cfg.clone(), result.unwrap_err().to_string())
    }

    fn aside_of(cfg: &Config) -> PathBuf {
        let dirs: Vec<PathBuf> = std::fs::read_dir(&cfg.data_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| file_name(p).starts_with("pre-restore-"))
            .collect();
        assert_eq!(dirs.len(), 1, "{dirs:?}");
        dirs[0].clone()
    }

    #[tokio::test]
    async fn failure_after_moving_aside_says_where_the_old_data_is() {
        let (_b, cfg, err) = failing_force("place").await;
        let aside = aside_of(&cfg);
        assert!(err.contains(&aside.display().to_string()), "{err}");
        assert!(err.contains("partial restore"), "{err}");
        assert!(err.contains("fpost restore --force"), "{err}");
        assert!(
            err.contains("featherpost.db, featherpost.db-wal, media"),
            "{err}"
        );
        assert_eq!(
            std::fs::read(aside.join("featherpost.db")).unwrap(),
            b"old db"
        );
        assert_eq!(
            std::fs::read(aside.join("featherpost.db-wal")).unwrap(),
            b"old wal"
        );
        assert_eq!(std::fs::read(aside.join("media/old.jpg")).unwrap(), b"old");
        assert!(!restoring(&cfg).exists());
        assert!(!cfg.tmp_dir().join("restore").exists());
    }

    #[tokio::test]
    async fn failure_while_moving_aside_names_what_moved() {
        // The second item (the -wal) does not move.
        let (_b, cfg, err) = failing_force("move:1").await;
        let aside = aside_of(&cfg);
        assert!(err.contains(&aside.display().to_string()), "{err}");
        assert!(err.contains(": featherpost.db. "), "{err}");
        assert_eq!(
            std::fs::read(aside.join("featherpost.db")).unwrap(),
            b"old db"
        );
        // What did not move is where it was.
        assert_eq!(
            std::fs::read(with_suffix(&cfg.database_path, "-wal")).unwrap(),
            b"old wal"
        );
        assert_eq!(
            std::fs::read(cfg.data_dir.join("media/old.jpg")).unwrap(),
            b"old"
        );
        assert!(!restoring(&cfg).exists());
    }

    /// Replace the first pack of `stamp` with a zip of `entries` and point
    /// the (plain) manifest at it; `edit` may change the manifest further.
    fn tamper(
        f: &Fixture,
        stamp: &str,
        entries: &[(&str, &[u8])],
        edit: impl FnOnce(&mut Manifest),
    ) {
        let root = f.dir.path().join("remote");
        let mut m = f.manifest(stamp, None);
        let pack_path = root.join(&m.packs[0].name);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&pack_path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
        let (size, sha256) = crypt::sha256_file(&pack_path).unwrap();
        m.packs[0].size = size;
        m.packs[0].sha256 = sha256;
        edit(&mut m);
        let json = f.dir.path().join("tampered.json");
        std::fs::write(&json, serde_json::to_vec(&m).unwrap()).unwrap();
        crypt::seal_file(
            &json,
            &root.join(mf::manifest_name(stamp, false)),
            true,
            None,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn restore_rejects_unsafe_entry_paths() {
        for bad in ["../../etc/passwd", "media/../secrets/x", "/etc/passwd"] {
            let f = Fixture::new().await;
            f.write("media/ab/1.jpg", b"one");
            let stamp = success(&f.run(RunKind::Manual, 0).await);
            // In the pack only.
            tamper(
                &f,
                &stamp,
                &[("media/ab/1.jpg", b"one"), (bad, b"evil")],
                |_| {},
            );
            let b = tempfile::tempdir().unwrap();
            let cfg = cfg_b(b.path(), None);
            let err = restore(&cfg, &remote_of(&f), None, &opts())
                .await
                .unwrap_err();
            assert_eq!(err.code(), "integrity", "{bad}: {err}");
            assert_nothing_written(&cfg);
            assert!(!b.path().join("etc").exists());

            // In the manifest too.
            tamper(
                &f,
                &stamp,
                &[("media/ab/1.jpg", b"one"), (bad, b"evil")],
                |m| {
                    m.files.push(mf::FileEntry {
                        path: bad.to_string(),
                        size: 4,
                        mtime_ns: 0,
                        pack: 1,
                    });
                },
            );
            let err = restore(&cfg, &remote_of(&f), None, &opts())
                .await
                .unwrap_err();
            assert_eq!(err.code(), "integrity", "{bad}: {err}");
            assert_nothing_written(&cfg);
            assert!(!b.path().join("etc").exists());
        }
    }

    #[tokio::test]
    async fn restore_detects_a_damaged_pack() {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        success(&f.run(RunKind::Manual, 0).await);
        let pack = f.objects("pack").await.remove(0);
        let path = f.dir.path().join("remote").join(&pack.name);
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&path, bytes).unwrap();
        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        let err = restore(&cfg, &remote_of(&f), None, &opts())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "integrity");
        assert!(err.to_string().contains("SHA-256"), "{err}");
        assert_nothing_written(&cfg);
    }

    #[tokio::test]
    async fn restore_wrong_passphrase_writes_nothing() {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        let mut cfg_a = (*f.state.cfg).clone();
        cfg_a.backup.passphrase = Some(Secret::new(PASS));
        success(&f.run_with(&cfg_a, RunKind::Manual, 0).await);

        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        for pass in [Some("another passphrase here"), None] {
            let err = restore(&cfg, &remote_of(&f), pass, &opts())
                .await
                .unwrap_err();
            assert_eq!(err.code(), "passphrase");
            assert_nothing_written(&cfg);
        }
        // The right one works.
        restore(&cfg, &remote_of(&f), Some(PASS), &opts())
            .await
            .unwrap();
        assert!(cfg.data_dir.join("media/ab/1.jpg").exists());
    }

    #[tokio::test]
    async fn restore_picks_snapshot_by_stamp() {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        let first = success(&f.run(RunKind::Manual, 0).await);
        f.write("media/cd/2.jpg", b"two");
        success(&f.run(RunKind::Manual, 1).await);

        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        let unknown = RestoreOptions {
            snapshot: Some("20200101T000000Z".into()),
            ..opts()
        };
        let err = restore(&cfg, &remote_of(&f), None, &unknown)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("--list"), "{err}");
        assert_nothing_written(&cfg);

        let pick = RestoreOptions {
            snapshot: Some(first.clone()),
            ..opts()
        };
        let report = restore(&cfg, &remote_of(&f), None, &pick).await.unwrap();
        assert!(
            matches!(&report, RestoreReport::Restored { stamp, files: 1, .. } if *stamp == first),
            "{report:?}"
        );
        assert!(cfg.data_dir.join("media/ab/1.jpg").exists());
        assert!(!cfg.data_dir.join("media/cd").exists());
    }

    #[tokio::test]
    async fn list_prints_backups() {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        let first = success(&f.run(RunKind::Manual, 0).await);
        let mut cfg_a = (*f.state.cfg).clone();
        cfg_a.backup.passphrase = Some(Secret::new(PASS));
        let second = success(&f.run_with(&cfg_a, RunKind::Manual, 1).await);

        let listed = list(&f.state.cfg, &remote_of(&f), None).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].stamp, first);
        assert!(!listed[0].encrypted && listed[0].readable);
        let m = f.manifest(&first, None);
        assert_eq!(
            listed[0].size,
            m.snapshot.size + m.packs.iter().map(|p| p.size).sum::<u64>()
        );
        assert_eq!(listed[1].stamp, second);
        assert!(listed[1].encrypted && !listed[1].readable);
        assert!(listed[1].size > 0);

        let listed = list(&f.state.cfg, &remote_of(&f), Some(PASS)).unwrap();
        assert!(listed[1].readable);

        // Through `restore`, which writes nothing (no data folder yet).
        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        let report = restore(
            &cfg,
            &remote_of(&f),
            None,
            &RestoreOptions {
                list: true,
                ..opts()
            },
        )
        .await
        .unwrap();
        assert!(matches!(report, RestoreReport::Listed(ref l) if l.len() == 2));
        assert!(!cfg.data_dir.exists());
    }

    #[tokio::test]
    async fn check_mode_writes_nothing() {
        let f = Fixture::new().await;
        add_posts(&f, &["one"]).await;
        f.write("media/ab/1.jpg", b"one");
        f.write("pages/p.html", b"p");
        let stamp = success(&f.run(RunKind::Manual, 0).await);
        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        let check = RestoreOptions {
            check: true,
            ..opts()
        };
        let report = restore(&cfg, &remote_of(&f), None, &check).await.unwrap();
        assert_eq!(
            report,
            RestoreReport::Checked {
                stamp,
                posts: 1,
                files: 2
            }
        );
        assert!(!cfg.data_dir.exists());
        // Every pack was hashed while downloaded, none kept as a file.
        let remote = remote_of(&f);
        restore(&cfg, &remote, None, &check).await.unwrap();
        let calls = remote.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|c| c.starts_with("hash packs/")),
            "{calls:?}"
        );
        assert!(
            calls.iter().all(|c| !c.starts_with("get packs/")),
            "{calls:?}"
        );

        // A pack with the right size and a changed byte fails.
        let pack = f.objects("pack").await.remove(0);
        let path = f.dir.path().join("remote").join(&pack.name);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[10] ^= 0x01;
        std::fs::write(&path, bytes).unwrap();
        let err = restore(&cfg, &remote_of(&f), None, &check)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "integrity");
        assert!(!cfg.data_dir.exists());
    }

    #[tokio::test]
    async fn check_and_list_work_under_data_tmp_when_it_exists() {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        success(&f.run(RunKind::Manual, 0).await);
        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        let scratch = cfg.tmp_dir().join("restore-check");
        for opts in [
            RestoreOptions {
                check: true,
                ..opts()
            },
            RestoreOptions {
                list: true,
                ..opts()
            },
        ] {
            let remote = remote_of(&f);
            restore(&cfg, &remote, None, &opts).await.unwrap();
            let got = remote.got_to.lock().unwrap().clone();
            assert!(!got.is_empty());
            for path in &got {
                assert!(
                    path.starts_with(&scratch),
                    "{} outside {}",
                    path.display(),
                    scratch.display()
                );
            }
            assert!(!scratch.exists(), "the working folder is removed");
        }
        // Nothing else was written in the data folder.
        let left: Vec<_> = walkdir(&cfg.data_dir);
        assert!(left.iter().all(|p| p.is_dir()), "{left:?}");
    }

    fn walkdir(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.extend(walkdir(&path));
            }
            out.push(path);
        }
        out
    }

    #[tokio::test]
    async fn unreadable_old_chain_marked() {
        let f = Fixture::new().await;
        f.write("media/ab/1.jpg", b"one");
        let mut cfg_a = (*f.state.cfg).clone();
        cfg_a.backup.passphrase = Some(Secret::new("the old passphrase"));
        let old = success(&f.run_with(&cfg_a, RunKind::Manual, 0).await);
        cfg_a.backup.passphrase = Some(Secret::new(PASS));
        let new = success(&f.run_with(&cfg_a, RunKind::Manual, 1).await);

        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), Some(PASS));
        restore(&cfg, &remote_of(&f), Some(PASS), &opts())
            .await
            .unwrap();
        let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        let manifests = repo::backups::manifests(&db.read, "s3").await.unwrap();
        let state: Vec<(&str, bool)> = manifests
            .iter()
            .map(|m| (m.stamp.as_str(), m.unreadable))
            .collect();
        assert_eq!(state, [(old.as_str(), true), (new.as_str(), false)]);
        assert!(
            repo::backups::manifest_pack_ids(&db.read, manifests[0].id)
                .await
                .unwrap()
                .is_empty()
        );
        // The sent files point at the new chain's pack only.
        let packs = repo::backups::objects_of_kind(&db.read, "s3", "pack")
            .await
            .unwrap();
        assert_eq!(packs.len(), 2);
        let new_pack = packs.iter().find(|p| p.stamp == new).unwrap();
        let sent = repo::backups::sent_files(&db.read).await.unwrap();
        assert!(sent.values().all(|s| s.pack_id == new_pack.id));
        let key_id: String =
            repo::settings::get(&db.read, crate::services::backup::run::KEY_ID_KEY)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(key_id, crypt::key_id(Some(PASS)));
    }
}
