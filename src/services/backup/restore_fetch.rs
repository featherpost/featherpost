//! Reading a backup at the destination, for a restore or a check: the
//! remote names and stamps, the manifest to use, the packs and the
//! snapshot downloaded and verified, and the working folders they go to.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;

use super::manifest::{FileEntry, Manifest, ObjRef};
use super::pack;
use super::work::remove_work;
use super::{BackupError, crypt};
use crate::config::Config;
use crate::services::remote::{Remote, RemoteEntry};

/// The kinds of remote objects a backup is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Manifest,
    Snapshot,
    Pack,
}

impl Kind {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::Snapshot => "snapshot",
            Self::Pack => "pack",
        }
    }
}

/// The kind and stamp of a remote name this blog writes (see
/// [`manifest::manifest_name`] and its siblings); `None` for anything else.
pub(super) fn parse_name(name: &str) -> Option<(Kind, &str)> {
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
pub(super) struct Scratch {
    dir: PathBuf,
    base: Option<PathBuf>,
}

impl Scratch {
    /// `dir`, emptied first.
    pub(super) fn at(dir: PathBuf) -> Result<Self, BackupError> {
        remove_work(&dir)?;
        fs::create_dir_all(&dir)?;
        Ok(Self { dir, base: None })
    }

    /// A new folder (mode 0700) in the system's temporary folder (which
    /// honours `TMPDIR`), for the manifests read by [`super::restore_state::rebuild_state`].
    pub(super) fn outside(label: &str) -> Result<Self, BackupError> {
        Self::new_in(&std::env::temp_dir(), label, None)
    }

    /// The folder of `--list` and `--check`: under `DATA_DIR/tmp/restore-check`
    /// when the data folder exists (on disk; the system's temporary folder
    /// may be a small RAM disk, as in the Docker setup), else in the
    /// system's temporary folder. Only the downloaded manifests and the
    /// snapshot go there; packs are checked as they stream.
    pub(super) fn for_check(cfg: &Config, label: &str) -> Result<Self, BackupError> {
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

    pub(super) fn path(&self) -> &Path {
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
pub(super) fn random_hex() -> Result<String, BackupError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| BackupError::Io(e.to_string()))?;
    Ok(format!("{:016x}", u64::from_le_bytes(bytes)))
}

/// `path` with `suffix` appended to its file name.
pub(super) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(super) fn listing_of(remote: &dyn Remote) -> Result<HashMap<String, RemoteEntry>, BackupError> {
    Ok(remote
        .list("")?
        .into_iter()
        .map(|e| (e.name.clone(), e))
        .collect())
}

/// The manifests in `entries`, oldest first.
pub(super) fn manifests<'a>(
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

pub(super) fn pick<'a>(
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
pub(super) fn read_manifest(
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
pub(super) fn validate(m: &Manifest) -> Result<(), BackupError> {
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
pub(super) fn fetch_verified(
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
pub(super) fn verify_streamed(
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
pub(super) fn fetch_packs(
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
pub(super) fn fetch_snapshot(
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
pub(super) async fn inspect(path: &Path, m: &Manifest) -> Result<i64, BackupError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::backup::manifest as mf;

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
}
