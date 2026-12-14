//! The data folder during a restore: the lock that keeps the server and a
//! restore apart, what a restore would replace, moving it aside with
//! `--force`, and putting the restored folders in place.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use jiff::Timestamp;
use rustix::fs::FlockOperation;

use super::BackupError;
use super::manifest::{self, ROOTS};
use super::restore_fetch::with_suffix;
use crate::config::Config;

/// The lock file in the data folder: `fpost restore` holds it exclusively,
/// `serve` shared, so neither starts while the other runs.
pub const LOCK_FILE: &str = "restore.lock";

/// The lock on the data folder: exclusive for a restore, shared for the
/// server. Released when dropped (or when the process ends).
pub struct DataLock(#[allow(dead_code)] File);

pub(super) fn lock_file(data_dir: &Path) -> io::Result<File> {
    open_lock(data_dir, LOCK_FILE)
}

fn open_lock(data_dir: &Path, name: &str) -> io::Result<File> {
    fs::create_dir_all(data_dir)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join(name))
}

/// The file only one `fpost serve` may lock at a time.
pub const SERVE_LOCK_FILE: &str = "serve.lock";

/// The exclusive lock of the one server on a data folder: two servers
/// would each run the jobs, cache pages the other changes and fight over
/// the single SQLite writer. An error while another server holds it.
pub fn lock_single_server(data_dir: &Path) -> anyhow::Result<DataLock> {
    let path = data_dir.join(SERVE_LOCK_FILE);
    let file = open_lock(data_dir, SERVE_LOCK_FILE)
        .with_context(|| format!("cannot open {}", path.display()))?;
    if try_lock(&file, FlockOperation::NonBlockingLockExclusive)
        .with_context(|| format!("cannot lock {}", path.display()))?
    {
        return Ok(DataLock(file));
    }
    anyhow::bail!(
        "another `fpost serve` is running on this data folder ({SERVE_LOCK_FILE} is locked); \
         stop it first"
    )
}

/// `false` when another process holds a conflicting lock.
pub(super) fn try_lock(file: &File, op: FlockOperation) -> io::Result<bool> {
    match rustix::fs::flock(file, op) {
        Ok(()) => Ok(true),
        Err(err) if err == rustix::io::Errno::WOULDBLOCK => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// Take the data folder for a restore: an exclusive lock on
/// `DATA_DIR/restore.lock`, without waiting. Refused while a server (which
/// holds a shared lock) or another restore uses the folder.
pub fn lock_for_restore(data_dir: &Path) -> Result<DataLock, BackupError> {
    let file = lock_file(data_dir)?;
    if try_lock(&file, FlockOperation::NonBlockingLockExclusive)? {
        return Ok(DataLock(file));
    }
    Err(BackupError::Io(format!(
        "the data folder is in use ({LOCK_FILE} is locked): stop the server and any other `fpost restore` first"
    )))
}

/// The server's shared lock on `DATA_DIR/restore.lock`, held while it runs;
/// an error while `fpost restore` holds the folder.
pub fn lock_for_serve(data_dir: &Path) -> anyhow::Result<DataLock> {
    let path = data_dir.join(LOCK_FILE);
    let file = lock_file(data_dir).with_context(|| format!("cannot open {}", path.display()))?;
    if try_lock(&file, FlockOperation::NonBlockingLockShared)
        .with_context(|| format!("cannot lock {}", path.display()))?
    {
        return Ok(DataLock(file));
    }
    anyhow::bail!(
        "`fpost restore` is running on this data folder ({LOCK_FILE} is locked); try again when it has finished"
    )
}

pub(super) fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub(super) fn refusal(in_way: &[PathBuf]) -> Result<(), BackupError> {
    if in_way.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = in_way.iter().map(|p| file_name(p)).collect();
    Err(BackupError::Io(format!(
        "the data folder already holds a blog ({}); run `fpost restore --force` to move it into pre-restore-<stamp>/ first",
        names.join(", ")
    )))
}

/// Refuse early (before any download or passphrase prompt) when the data
/// folder already holds a blog and `--force` was not given. The restore
/// checks again under its lock.
pub fn refuse_existing(cfg: &Config) -> Result<(), BackupError> {
    refusal(&in_the_way(cfg)?)
}

/// What a restore would replace: the database files that exist and the
/// backed-up folders that hold anything.
pub(super) fn in_the_way(cfg: &Config) -> io::Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = ["", "-wal", "-shm", "-journal"]
        .iter()
        .map(|side| with_suffix(&cfg.database_path, side))
        .filter(|p| p.symlink_metadata().is_ok())
        .collect();
    for root in ROOTS {
        let path = cfg.data_dir.join(root);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
            Ok(meta) if meta.is_dir() && fs::read_dir(&path)?.next().is_none() => {}
            Ok(_) => found.push(path),
        }
    }
    Ok(found)
}

/// The first of `paths` on another file system than `data_dir`, where the
/// moved-aside folder is made (a rename cannot cross file systems).
pub(super) fn on_another_device(paths: &[PathBuf], data_dir: &Path) -> io::Result<Option<PathBuf>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if paths.is_empty() {
            return Ok(None);
        }
        let home = fs::metadata(data_dir)?.dev();
        for path in paths {
            if fs::symlink_metadata(path)?.dev() != home {
                return Ok(Some(path.clone()));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (paths, data_dir); // Only Unix is supported for serving.
    Ok(None)
}

/// A new `pre-restore-<stamp>/` folder in the data folder, for the data a
/// `--force` restore moves aside (by rename: nothing is copied or deleted).
pub(super) fn aside_dir(data_dir: &Path, now: Timestamp) -> Result<PathBuf, BackupError> {
    let base = format!("pre-restore-{}", manifest::stamp(now));
    let mut dir = data_dir.join(&base);
    let mut n = 1;
    loop {
        match fs::create_dir(&dir) {
            Ok(()) => break,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                n += 1;
                dir = data_dir.join(format!("{base}-{n}"));
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(dir)
}

/// The first of `<db>-wal`, `-shm` and `-journal` that exists: a database
/// renamed next to one of them would be read with it.
pub(super) fn db_side_file(db: &Path) -> Option<PathBuf> {
    ["-wal", "-shm", "-journal"]
        .iter()
        .map(|side| with_suffix(db, side))
        .find(|p| p.symlink_metadata().is_ok())
}

/// The error of a restore that stopped after data was moved into `dir`:
/// where the old data is, that the data folder may be partly restored,
/// and what to do next.
pub(super) fn after_move_error(
    dir: &Path,
    data_dir: &Path,
    moved: &[String],
    err: &BackupError,
) -> BackupError {
    let cause = match err {
        BackupError::Io(text) => text.clone(),
        other => other.to_string(),
    };
    let moved = if moved.is_empty() {
        "nothing yet".to_string()
    } else {
        moved.join(", ")
    };
    BackupError::Io(format!(
        "the restore stopped after it began moving the previous data aside: {cause}. \
         Moved into {dir}: {moved}. Nothing was deleted, but {data} may now hold a partial restore. \
         Fix the cause and run `fpost restore --force` again, or move the contents of {dir} back into {data}.",
        dir = dir.display(),
        data = data_dir.display(),
    ))
}

/// Move the staged folders into the data folder. A folder still there is
/// empty (see [`in_the_way`]); `remove_dir` refuses anything else.
pub(super) fn place(staging: &Path, data_dir: &Path) -> Result<(), BackupError> {
    for root in ROOTS {
        let from = staging.join(root);
        if !from.exists() {
            continue;
        }
        let to = data_dir.join(root);
        match fs::remove_dir(&to) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
        fs::rename(&from, &to)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_on_the_data_disk_can_be_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("blog.db");
        fs::write(&db, b"x").unwrap();
        assert_eq!(on_another_device(&[db], dir.path()).unwrap(), None);
        assert_eq!(on_another_device(&[], Path::new("/missing")).unwrap(), None);
        #[cfg(target_os = "linux")]
        {
            // /proc is always its own file system.
            let other = PathBuf::from("/proc/self");
            assert_eq!(
                on_another_device(std::slice::from_ref(&other), dir.path()).unwrap(),
                Some(other)
            );
        }
    }

    #[test]
    fn restore_lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock_for_restore(dir.path()).unwrap();
        assert!(lock_for_restore(dir.path()).is_err());
        let err = lock_for_serve(dir.path()).err().unwrap();
        assert!(format!("{err:#}").contains("fpost restore"), "{err:#}");
        drop(held);
        let serving = lock_for_serve(dir.path()).unwrap();
        // A second server instance may share it; a restore may not.
        let _also = lock_for_serve(dir.path()).unwrap();
        let err = lock_for_restore(dir.path()).err().unwrap();
        assert!(err.to_string().contains("server"), "{err}");
        drop(serving);
    }

    #[tokio::test]
    async fn refuse_existing_checks_without_a_lock() {
        let b = tempfile::tempdir().unwrap();
        let data = b.path().join("b").to_string_lossy().into_owned();
        let cfg = Config::from_lookup(|key| (key == "DATA_DIR").then(|| data.clone())).unwrap();
        refuse_existing(&cfg).unwrap();
        std::fs::create_dir_all(cfg.data_dir.join("pages")).unwrap();
        refuse_existing(&cfg).unwrap();
        std::fs::write(cfg.data_dir.join("pages/p.html"), b"p").unwrap();
        assert!(
            refuse_existing(&cfg)
                .unwrap_err()
                .to_string()
                .contains("--force")
        );
    }
}
