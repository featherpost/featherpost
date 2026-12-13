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

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use jiff::Timestamp;
use rustix::fs::FlockOperation;

use super::manifest::{self, FileEntry, Manifest, ObjRef, ROOTS};
use super::pack;
use super::remote::drive::{self, DriveEndpoints, DriveToken};
use super::remote::{Remote, RemoteEntry};
use super::run::{
    CHAIN_KEY, KEY_ID_KEY, LAST_GOOD_AT_KEY, LAST_SEQ_KEY, blocking, place_prefix, remove_work,
};
use super::{BackupError, DESTINATION_KEY, Destination, LAST_SUCCESS_AT_KEY, crypt};
use crate::config::Config;
use crate::db::Db;
use crate::repo;
use crate::repo::backups::{NewObject, RunCounts};

/// The lock file in the data folder: `fpost restore` holds it exclusively,
/// `serve` shared, so neither starts while the other runs.
pub const LOCK_FILE: &str = "restore.lock";

/// The redirect of the terminal Drive connection. Google sends the browser
/// there; the page does not load and the owner pastes its address back.
pub const PASTE_REDIRECT: &str = "http://localhost";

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

/// The kinds of remote objects a backup is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Manifest,
    Snapshot,
    Pack,
}

impl Kind {
    fn code(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::Snapshot => "snapshot",
            Self::Pack => "pack",
        }
    }
}

/// The kind and stamp of a remote name this blog writes (see
/// [`manifest::manifest_name`] and its siblings); `None` for anything else.
fn parse_name(name: &str) -> Option<(Kind, &str)> {
    let name = name.strip_suffix(".age").unwrap_or(name);
    let (kind, stamp) = if let Some(rest) = name.strip_prefix("manifests/") {
        (Kind::Manifest, rest.strip_suffix(".json.gz")?)
    } else if let Some(rest) = name.strip_prefix("snapshots/") {
        (Kind::Snapshot, rest.strip_suffix(".db.gz")?)
    } else {
        let rest = name.strip_prefix("packs/")?;
        let (stamp, n) = rest.strip_suffix(".zip")?.rsplit_once('-')?;
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (Kind::Pack, stamp)
    };
    stamp_time(stamp)?;
    Some((kind, stamp))
}

/// The time a stamp (`20261212T090200Z`) stands for.
pub fn stamp_time(stamp: &str) -> Option<Timestamp> {
    let b = stamp.as_bytes();
    let digits = |r: std::ops::Range<usize>| r.into_iter().all(|i| b[i].is_ascii_digit());
    if b.len() != 16 || !digits(0..8) || b[8] != b'T' || !digits(9..15) || b[15] != b'Z' {
        return None;
    }
    let s = |r: std::ops::Range<usize>| &stamp[r];
    format!(
        "{}-{}-{}T{}:{}:{}Z",
        s(0..4),
        s(4..6),
        s(6..8),
        s(9..11),
        s(11..13),
        s(13..15)
    )
    .parse()
    .ok()
}

/// A working folder, removed with what it holds when dropped; its parent
/// too when that is `base` and nothing else is left in it.
struct Scratch {
    dir: PathBuf,
    base: Option<PathBuf>,
}

impl Scratch {
    /// `dir`, emptied first.
    fn at(dir: PathBuf) -> Result<Self, BackupError> {
        remove_work(&dir)?;
        fs::create_dir_all(&dir)?;
        Ok(Self { dir, base: None })
    }

    /// A new folder (mode 0700) in the system's temporary folder (which
    /// honours `TMPDIR`), for the manifests read by [`rebuild_state`].
    fn outside(label: &str) -> Result<Self, BackupError> {
        Self::new_in(&std::env::temp_dir(), label, None)
    }

    /// The folder of `--list` and `--check`: under `DATA_DIR/tmp/restore-check`
    /// when the data folder exists (on disk; the system's temporary folder
    /// may be a small RAM disk, as in the Docker setup), else in the
    /// system's temporary folder. Only the downloaded manifests and the
    /// snapshot go there; packs are checked as they stream.
    fn for_check(cfg: &Config, label: &str) -> Result<Self, BackupError> {
        if cfg.data_dir.is_dir() {
            let base = cfg.tmp_dir().join("restore-check");
            fs::create_dir_all(&base)?;
            Self::new_in(&base, label, Some(base.clone()))
        } else {
            Self::outside(label)
        }
    }

    fn new_in(parent: &Path, label: &str, base: Option<PathBuf>) -> Result<Self, BackupError> {
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = parent.join(format!("fpost-{label}-{}", random_hex()?));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self { dir, base })
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(err) = remove_work(&self.dir) {
            tracing::warn!(%err, "cannot remove a restore working folder");
        }
        if let Some(base) = &self.base {
            // Still used by another check: left for it.
            let _ = fs::remove_dir(base);
        }
    }
}

/// 16 random hex digits.
fn random_hex() -> Result<String, BackupError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| BackupError::Io(e.to_string()))?;
    Ok(format!("{:016x}", u64::from_le_bytes(bytes)))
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

/// `path` with `suffix` appended to its file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The lock on the data folder: exclusive for a restore, shared for the
/// server. Released when dropped (or when the process ends).
pub struct DataLock(#[allow(dead_code)] File);

fn lock_file(data_dir: &Path) -> io::Result<File> {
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
fn try_lock(file: &File, op: FlockOperation) -> io::Result<bool> {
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

/// The manifests in `entries`, oldest first.
fn manifests<'a>(
    entries: impl IntoIterator<Item = &'a RemoteEntry>,
) -> Vec<(&'a str, &'a RemoteEntry)> {
    let mut found: Vec<(&str, &RemoteEntry)> = entries
        .into_iter()
        .filter_map(|e| match parse_name(&e.name) {
            Some((Kind::Manifest, stamp)) => Some((stamp, e)),
            _ => None,
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(b.0));
    found
}

fn pick<'a>(
    entries: impl IntoIterator<Item = &'a RemoteEntry>,
    stamp: Option<&str>,
) -> Result<RemoteEntry, BackupError> {
    let found = manifests(entries);
    match stamp {
        Some(stamp) => found
            .iter()
            .find(|(s, _)| *s == stamp)
            .map(|(_, e)| (*e).clone())
            .ok_or_else(|| {
                BackupError::Io(format!(
                    "no backup has the stamp {stamp}; `fpost restore --list` shows them"
                ))
            }),
        None => found
            .last()
            .map(|(_, e)| (*e).clone())
            .ok_or_else(|| BackupError::Io("no backup was found at the destination".into())),
    }
}

/// The manifest of the backup to use: the one with `stamp`, else the newest.
pub fn chosen(remote: &dyn Remote, stamp: Option<&str>) -> Result<RemoteEntry, BackupError> {
    pick(&remote.list("manifests/")?, stamp)
}

/// Download and open the manifest `entry` in `work`.
fn read_manifest(
    remote: &dyn Remote,
    entry: &RemoteEntry,
    work: &Path,
    passphrase: Option<&str>,
) -> Result<Manifest, BackupError> {
    let sealed = work.join("manifest.sealed");
    let json = work.join("manifest.json");
    let read = || -> Result<Manifest, BackupError> {
        remote.get(&entry.name, entry.id.as_deref(), &sealed)?;
        crypt::open_file(&sealed, &json, true, passphrase)?;
        serde_json::from_slice(&fs::read(&json)?).map_err(|e| {
            BackupError::Integrity(format!("the manifest {} is damaged: {e}", entry.name))
        })
    };
    let result = read();
    // Read (or not): the downloaded copies are not needed either way.
    let _ = fs::remove_file(&sealed);
    let _ = fs::remove_file(&json);
    let m = result?;
    let stamp = parse_name(&entry.name).map(|(_, stamp)| stamp);
    if m.format != Manifest::FORMAT || stamp != Some(m.stamp.as_str()) {
        return Err(BackupError::Integrity(format!(
            "the manifest {} is not one this version can read",
            entry.name
        )));
    }
    Ok(m)
}

/// A manifest a restore can follow: its snapshot and packs have the names
/// this blog writes, and each file is under `media/`, `pages/` or
/// `themes/`, listed once, in a pack the manifest lists.
fn validate(m: &Manifest) -> Result<(), BackupError> {
    let bad = |what: &str| {
        Err(BackupError::Integrity(format!(
            "the manifest {}: {what}",
            m.stamp
        )))
    };
    if parse_name(&m.snapshot.name).map(|(k, _)| k) != Some(Kind::Snapshot) {
        return bad("unexpected snapshot name");
    }
    if m.packs
        .iter()
        .any(|p| parse_name(&p.name).map(|(k, _)| k) != Some(Kind::Pack))
    {
        return bad("unexpected pack name");
    }
    let mut seen = HashSet::new();
    for f in &m.files {
        if pack::safe_entry_path(&f.path).is_none() {
            return bad("a file path is not under media/, pages/ or themes/");
        }
        if !seen.insert(f.path.as_str()) {
            return bad("a file is listed twice");
        }
        if f.pack == 0 || f.pack as usize > m.packs.len() {
            return bad("a file is in a pack the manifest does not list");
        }
    }
    Ok(())
}

/// Download `obj` into `to` and compare its size and SHA-256 with the
/// manifest's: a truncated or altered download is refused (and removed).
fn fetch_verified(
    remote: &dyn Remote,
    listing: &HashMap<String, RemoteEntry>,
    obj: &ObjRef,
    to: &Path,
) -> Result<(), BackupError> {
    let entry = listing.get(&obj.name).ok_or(BackupError::PackMissing)?;
    remote.get(&obj.name, entry.id.as_deref(), to)?;
    let (size, sha256) = crypt::sha256_file(to)?;
    if size != obj.size || sha256 != obj.sha256 {
        // A partial download is useless; the error below says why.
        let _ = fs::remove_file(to);
        return Err(BackupError::Integrity(format!(
            "{} is damaged: its size or SHA-256 does not match the manifest",
            obj.name
        )));
    }
    Ok(())
}

/// Download `obj` without keeping it, hashing it as it arrives, and compare
/// its size and SHA-256 with the manifest's.
fn verify_streamed(
    remote: &dyn Remote,
    listing: &HashMap<String, RemoteEntry>,
    obj: &ObjRef,
) -> Result<(), BackupError> {
    let entry = listing.get(&obj.name).ok_or(BackupError::PackMissing)?;
    let (size, sha256) = remote.get_hashed(&obj.name, entry.id.as_deref())?;
    if size != obj.size || sha256 != obj.sha256 {
        return Err(BackupError::Integrity(format!(
            "{} is damaged: its size or SHA-256 does not match the manifest",
            obj.name
        )));
    }
    Ok(())
}

/// Download every pack, one at a time, and check its SHA-256; with
/// `staging`, also extract the manifest's files of each pack there.
/// Without, a pack is only hashed as it streams: no pack file is written.
/// Returns the files written.
fn fetch_packs(
    remote: &dyn Remote,
    listing: &HashMap<String, RemoteEntry>,
    m: &Manifest,
    work: &Path,
    staging: Option<&Path>,
    passphrase: Option<&str>,
) -> Result<u64, BackupError> {
    let mut by_pack: HashMap<u32, HashMap<String, FileEntry>> = HashMap::new();
    for f in &m.files {
        by_pack
            .entry(f.pack)
            .or_default()
            .insert(f.path.clone(), f.clone());
    }
    let sealed = work.join("pack.sealed");
    let zip = work.join("pack.zip");
    let mut written = 0;
    for (i, obj) in m.packs.iter().enumerate() {
        let Some(staging) = staging else {
            verify_streamed(remote, listing, obj)?;
            continue;
        };
        fetch_verified(remote, listing, obj, &sealed)?;
        let want = by_pack.remove(&(i as u32 + 1)).unwrap_or_default();
        let plain = if obj.name.ends_with(".age") {
            let opened = crypt::open_file(&sealed, &zip, false, passphrase);
            fs::remove_file(&sealed)?;
            opened?;
            &zip
        } else {
            &sealed
        };
        let extracted = pack::extract(plain, staging, &want);
        fs::remove_file(plain)?;
        written += extracted?;
    }
    Ok(written)
}

/// Download the snapshot, check its SHA-256 and decrypt it into `to`.
fn fetch_snapshot(
    remote: &dyn Remote,
    listing: &HashMap<String, RemoteEntry>,
    m: &Manifest,
    work: &Path,
    to: &Path,
    passphrase: Option<&str>,
) -> Result<(), BackupError> {
    let sealed = work.join("snapshot.sealed");
    fetch_verified(remote, listing, &m.snapshot, &sealed).map_err(|err| match err {
        BackupError::PackMissing => BackupError::Integrity(format!(
            "the snapshot {} is missing at the destination",
            m.snapshot.name
        )),
        other => other,
    })?;
    let opened = crypt::open_file(&sealed, to, true, passphrase);
    // The sealed copy is opened (or not); it is not needed either way.
    let _ = fs::remove_file(&sealed);
    opened
}

/// Open the snapshot at `path`: its integrity check must pass and, when the
/// manifest has it, its size must match. Returns the number of posts.
async fn inspect(path: &Path, m: &Manifest) -> Result<i64, BackupError> {
    let posts = super::check::inspect(path).await?;
    if let Some(expected) = m.snapshot.db_size {
        let size = fs::metadata(path)?.len();
        if size != expected {
            return Err(BackupError::Integrity(format!(
                "the snapshot has {size} bytes, the manifest says {expected}"
            )));
        }
    }
    // A read-only open of a WAL database may leave empty side files.
    for side in ["-wal", "-shm"] {
        // Absent files are the usual case; the next open recreates them.
        let _ = fs::remove_file(with_suffix(path, side));
    }
    Ok(posts)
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

fn listing_of(remote: &dyn Remote) -> Result<HashMap<String, RemoteEntry>, BackupError> {
    Ok(remote
        .list("")?
        .into_iter()
        .map(|e| (e.name.clone(), e))
        .collect())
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

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn refusal(in_way: &[PathBuf]) -> Result<(), BackupError> {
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
fn in_the_way(cfg: &Config) -> io::Result<Vec<PathBuf>> {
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
fn on_another_device(paths: &[PathBuf], data_dir: &Path) -> io::Result<Option<PathBuf>> {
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
fn aside_dir(data_dir: &Path, now: Timestamp) -> Result<PathBuf, BackupError> {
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
fn db_side_file(db: &Path) -> Option<PathBuf> {
    ["-wal", "-shm", "-journal"]
        .iter()
        .map(|side| with_suffix(db, side))
        .find(|p| p.symlink_metadata().is_ok())
}

/// The error of a restore that stopped after data was moved into `dir`:
/// where the old data is, that the data folder may be partly restored,
/// and what to do next.
fn after_move_error(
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
fn place(staging: &Path, data_dir: &Path) -> Result<(), BackupError> {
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

/// The run that took the restored snapshot was `running` in it: a backup
/// or an export ends as a success with the backup's stamp; a
/// `restore_check` (its snapshot taken mid-check) as interrupted. Without
/// this, the next start would mark it interrupted.
async fn settle_snapshot_run(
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
async fn forget_after_file(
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
async fn forget_chain(db: &Db, destination: Destination) -> anyhow::Result<()> {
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
struct Described {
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
fn sent_by(m: &Manifest, listing: &[RemoteEntry]) -> RunCounts {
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

/// Connect Google Drive from the terminal (spec "Drive on a new machine"):
/// print the consent address with `redirect_uri=http://localhost`, read
/// back the address the browser landed on, trade its code, find the backup
/// folder and save `secrets/drive.json`. The code is never printed or
/// logged.
pub fn drive_paste_flow(
    cfg: &Config,
    ep: &DriveEndpoints,
    read_line: &mut dyn FnMut() -> io::Result<String>,
    print: &mut dyn FnMut(&str),
) -> Result<DriveToken, BackupError> {
    let client = cfg.google.as_ref().ok_or(BackupError::NotConfigured)?;
    let pkce = drive::pkce()?;
    let state = random_hex()?;
    let url = drive::authorize_url(
        ep,
        &client.client_id,
        PASTE_REDIRECT,
        &state,
        &pkce.challenge,
    );
    print("To connect Google Drive, open this address in a browser and allow access:");
    print(&url);
    print(
        "The browser then lands on a page that does not load. Copy that page's address from the address bar and paste it here:",
    );
    let line = read_line()?;
    let code = code_from(&line, &state)?;
    let (refresh, email) = drive::exchange_code(ep, client, &code, &pkce.verifier, PASTE_REDIRECT)?;
    let access = drive::access_token(ep, client, &String::from_utf8_lossy(refresh.expose()))?;
    let folder_id = drive::find_or_create_folder(ep, &access)?;
    let token = DriveToken {
        refresh_token: refresh,
        email,
        folder_id,
        connected_at: crate::db::timestamp(Timestamp::now()),
    };
    drive::save_token(&cfg.secrets_dir(), &token)
        .map_err(|err| BackupError::Io(format!("{err:#}")))?;
    print(&format!("Google Drive connected ({}).", token.email));
    Ok(token)
}

/// The `code` of the pasted address, once its `state` matches.
fn code_from(line: &str, state: &str) -> Result<String, BackupError> {
    let url = url::Url::parse(line.trim()).map_err(|_| {
        BackupError::Io(
            "paste the whole address the browser shows (it starts with http://localhost)".into(),
        )
    })?;
    let pairs: HashMap<String, String> = url.query_pairs().into_owned().collect();
    if pairs.get("state").map(String::as_str) != Some(state) {
        return Err(BackupError::Io(
            "the pasted address does not belong to this sign-in (state mismatch); run the command again".into(),
        ));
    }
    if let Some(error) = pairs.get("error") {
        return Err(BackupError::Io(format!(
            "Google did not grant access: {error}"
        )));
    }
    pairs
        .get("code")
        .filter(|code| !code.is_empty())
        .cloned()
        .ok_or_else(|| {
            BackupError::Io("the pasted address has no code; paste the whole address".into())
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
    use std::io::Write as _;

    use super::*;
    use crate::app::AppState;
    use crate::config::Secret;
    use crate::repo;
    use crate::services::backup::crypt;
    use crate::services::backup::manifest::{self as mf, walk};
    use crate::services::backup::remote::test_support::FsRemote;
    use crate::services::backup::run::tests::{Fixture, S3_VARS};
    use crate::services::backup::run::{RunKind, RunOutcome, run};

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

    #[tokio::test]
    async fn refuse_existing_checks_without_a_lock() {
        let b = tempfile::tempdir().unwrap();
        let cfg = cfg_b(b.path(), None);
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

    #[test]
    fn names_parse_only_as_written() {
        let stamp = "20261212T090200Z";
        assert_eq!(
            parse_name(&mf::manifest_name(stamp, true)),
            Some((Kind::Manifest, stamp))
        );
        assert_eq!(
            parse_name(&mf::snapshot_name(stamp, false)),
            Some((Kind::Snapshot, stamp))
        );
        assert_eq!(
            parse_name(&mf::pack_name(stamp, 12, true)),
            Some((Kind::Pack, stamp))
        );
        for junk in [
            "packs/20261212T090200Z-.zip",
            "packs/20261212T090200Z-1.tar",
            "manifests/2026-12-12.json.gz",
            "snapshots/20261312T090200Z.db.gz",
            "../manifests/20261212T090200Z.json.gz",
            "other/20261212T090200Z.json.gz",
        ] {
            assert_eq!(parse_name(junk), None, "{junk}");
        }
        assert_eq!(
            stamp_time(stamp),
            Some("2026-12-12T09:02:00Z".parse().unwrap())
        );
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

    mod paste {
        use std::cell::RefCell;
        use std::rc::Rc;

        use base64::Engine as _;

        use super::*;
        use crate::services::backup::remote::drive::load_token;
        use crate::services::backup::remote::stub::{Reply, stub_replies};

        fn google_cfg(dir: &Path) -> Config {
            let data = dir.to_string_lossy().into_owned();
            Config::from_lookup(|key| match key {
                "DATA_DIR" => Some(data.clone()),
                "GOOGLE_CLIENT_ID" => Some("cid.apps.googleusercontent.com".into()),
                "GOOGLE_CLIENT_SECRET" => Some("GOCSPX-secret".into()),
                _ => None,
            })
            .unwrap()
        }

        fn endpoints(root: &url::Url) -> DriveEndpoints {
            DriveEndpoints {
                auth: format!("{root}auth"),
                token: format!("{root}token"),
                api: format!("{root}drive/v3"),
                upload: format!("{root}upload/drive/v3"),
                revoke: format!("{root}revoke"),
            }
        }

        fn google_replies() -> Vec<Reply> {
            let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(r#"{"email":"owner@example.com"}"#);
            vec![
                Reply::new(
                    200,
                    serde_json::json!({"access_token": "ya29.a", "expires_in": 3599,
                        "refresh_token": "1//refresh", "id_token": format!("e30.{payload}.c2ln")})
                    .to_string(),
                ),
                Reply::new(200, r#"{"access_token":"ya29.b","expires_in":3599}"#),
                Reply::new(200, r#"{"files":[{"id":"FOLDER1"}]}"#),
            ]
        }

        /// Runs the flow; `answer` turns the printed authorize URL's state
        /// into the pasted line.
        fn flow(
            cfg: &Config,
            ep: &DriveEndpoints,
            answer: impl Fn(&str) -> String,
        ) -> (Result<DriveToken, BackupError>, Vec<String>) {
            let printed = Rc::new(RefCell::new(Vec::<String>::new()));
            let out = printed.clone();
            let mut print = move |line: &str| out.borrow_mut().push(line.to_string());
            let seen = printed.clone();
            let mut read_line = move || {
                let lines = seen.borrow();
                let url = lines
                    .iter()
                    .find_map(|l| url::Url::parse(l.trim()).ok())
                    .expect("an authorize URL was printed");
                let state = url
                    .query_pairs()
                    .find(|(k, _)| k == "state")
                    .map(|(_, v)| v.into_owned())
                    .unwrap();
                let redirect = url
                    .query_pairs()
                    .find(|(k, _)| k == "redirect_uri")
                    .map(|(_, v)| v.into_owned())
                    .unwrap();
                assert_eq!(redirect, "http://localhost");
                Ok(answer(&state))
            };
            let result = drive_paste_flow(cfg, ep, &mut read_line, &mut print);
            let lines = printed.borrow().clone();
            (result, lines)
        }

        #[test]
        fn paste_flow_extracts_code() {
            let dir = tempfile::tempdir().unwrap();
            let cfg = google_cfg(dir.path());
            let (root, seen) = stub_replies(google_replies());
            let (result, printed) = flow(&cfg, &endpoints(&root), |state| {
                format!("  http://localhost/?state={state}&code=4/abc&scope=email\n")
            });
            let token = result.unwrap();
            assert_eq!(token.email, "owner@example.com");
            assert_eq!(token.folder_id, "FOLDER1");
            let saved = load_token(&cfg.secrets_dir()).unwrap().unwrap();
            assert_eq!(saved.refresh_token.expose(), b"1//refresh");
            let seen = seen.lock().unwrap();
            let form: Vec<(String, String)> = url::form_urlencoded::parse(&seen[0].body)
                .into_owned()
                .collect();
            let get = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
            assert_eq!(get("code"), Some("4/abc"));
            assert_eq!(get("redirect_uri"), Some("http://localhost"));
            assert!(get("code_verifier").is_some());
            // The code is never shown back.
            assert!(printed.iter().all(|l| !l.contains("4/abc")), "{printed:?}");
        }

        #[test]
        fn paste_flow_refuses_a_state_mismatch() {
            let dir = tempfile::tempdir().unwrap();
            let cfg = google_cfg(dir.path());
            let (root, seen) = stub_replies(Vec::new());
            let (result, _) = flow(&cfg, &endpoints(&root), |_| {
                "http://localhost/?state=forged&code=4/abc".into()
            });
            let err = result.unwrap_err();
            assert!(err.to_string().contains("state"), "{err}");
            assert!(!err.to_string().contains("4/abc"));
            assert!(seen.lock().unwrap().is_empty());
            assert!(load_token(&cfg.secrets_dir()).unwrap().is_none());

            // No code (the owner refused): a clear error, nothing called.
            let (result, _) = flow(&cfg, &endpoints(&root), |state| {
                format!("http://localhost/?state={state}&error=access_denied")
            });
            assert!(result.unwrap_err().to_string().contains("access_denied"));
            assert!(seen.lock().unwrap().is_empty());
        }

        #[test]
        fn paste_flow_needs_the_google_client() {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().to_string_lossy().into_owned();
            let cfg = Config::from_lookup(|k| (k == "DATA_DIR").then(|| data.clone())).unwrap();
            let ep = DriveEndpoints::google();
            let err =
                drive_paste_flow(&cfg, &ep, &mut || Ok(String::new()), &mut |_| {}).unwrap_err();
            assert_eq!(err.code(), "not_configured");
        }
    }
}
