//! What a backup is made of: remote object names, the manifest and the walk
//! of the files it covers.
//!
//! Remote names stay within `[A-Za-z0-9.-/]` and never hold `__` (the Drive
//! client maps `/` to `__`). A stamp is the run's start time at second
//! precision, so names are unique per run and never uploaded twice.

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The folders of the data directory a backup covers.
pub const ROOTS: [&str; 3] = ["media", "pages", "themes"];

/// `20261212T090200Z`.
pub fn stamp(t: jiff::Timestamp) -> String {
    t.strftime("%Y%m%dT%H%M%SZ").to_string()
}

fn checked(name: String) -> String {
    debug_assert!(
        !name.contains("__")
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'/')),
        "bad remote name {name}"
    );
    name
}

fn age(encrypted: bool) -> &'static str {
    if encrypted { ".age" } else { "" }
}

/// `snapshots/<stamp>.db.gz[.age]`.
pub fn snapshot_name(stamp: &str, encrypted: bool) -> String {
    checked(format!("snapshots/{stamp}.db.gz{}", age(encrypted)))
}

/// `manifests/<stamp>.json.gz[.age]`.
pub fn manifest_name(stamp: &str, encrypted: bool) -> String {
    checked(format!("manifests/{stamp}.json.gz{}", age(encrypted)))
}

/// `packs/<stamp>-<n>.zip[.age]`; `n` starts at 1.
pub fn pack_name(stamp: &str, n: u32, encrypted: bool) -> String {
    debug_assert!(n >= 1);
    checked(format!("packs/{stamp}-{n}.zip{}", age(encrypted)))
}

/// One uploaded object, as the manifest records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjRef {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    /// Size of the database before gzip (snapshot only).
    #[serde(default)]
    pub db_size: Option<u64>,
}

/// A file in the backup and the pack (1-based index into `packs`) that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub mtime_ns: i64,
    pub pack: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub stamp: String,
    pub version: String,
    pub encrypted: bool,
    pub key_id: String,
    pub snapshot: ObjRef,
    pub packs: Vec<ObjRef>,
    pub files: Vec<FileEntry>,
    /// A full copy made for download (M15); manifests of backups lack it.
    #[serde(default)]
    pub export: bool,
}

impl Manifest {
    pub const FORMAT: u32 = 1;
}

/// A file found by [`walk`]; `path` is relative to the data directory with
/// `/` separators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkedFile {
    pub path: String,
    pub size: u64,
    pub mtime_ns: i64,
}

/// The regular files under `media/`, `pages/` and `themes/`, sorted by path.
/// Symlinks and names starting with `.tmp-` are skipped, and so is a file
/// that vanishes during the walk.
pub fn walk(data_dir: &Path) -> io::Result<Vec<WalkedFile>> {
    let mut out = Vec::new();
    for root in ROOTS {
        walk_dir(&data_dir.join(root), root, &mut out)?;
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn walk_dir(dir: &Path, rel: &str, out: &mut Vec<WalkedFile>) -> io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        // A symlink or file where a folder should be.
        Err(err) if err.kind() == io::ErrorKind::NotADirectory => return Ok(()),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(".tmp-") {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = format!("{rel}/{name}");
        if kind.is_dir() {
            walk_dir(&entry.path(), &path, out)?;
        } else if kind.is_file() {
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            out.push(WalkedFile {
                path,
                size: meta.len(),
                mtime_ns: meta
                    .mtime()
                    .saturating_mul(1_000_000_000)
                    .saturating_add(meta.mtime_nsec()),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_format() {
        let t: jiff::Timestamp = "2026-12-12T09:02:00.789Z".parse().unwrap();
        assert_eq!(stamp(t), "20261212T090200Z");
        assert_eq!(
            snapshot_name("20261212T090200Z", false),
            "snapshots/20261212T090200Z.db.gz"
        );
        assert_eq!(
            manifest_name("20261212T090200Z", true),
            "manifests/20261212T090200Z.json.gz.age"
        );
        assert_eq!(
            pack_name("20261212T090200Z", 1, true),
            "packs/20261212T090200Z-1.zip.age"
        );
    }

    #[test]
    fn walk_skips_symlinks_tmp_and_other_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in ["media/ab", "pages", "themes/t", "secrets", "tmp", "backups"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in [
            "media/ab/x.jpg",
            "media/.tmp-up",
            "pages/p.html",
            "themes/t/a.css",
            "secrets/drive.json",
            "tmp/x",
            "backups/b",
            "featherpost.db",
        ] {
            std::fs::write(root.join(f), b"data").unwrap();
        }
        std::fs::create_dir_all(root.join("media/.tmp-dir")).unwrap();
        std::fs::write(root.join("media/.tmp-dir/y"), b"y").unwrap();
        std::os::unix::fs::symlink(root.join("secrets/drive.json"), root.join("media/link"))
            .unwrap();
        std::os::unix::fs::symlink(root.join("secrets"), root.join("pages/dirlink")).unwrap();

        let got = walk(root).unwrap();
        let paths: Vec<_> = got.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["media/ab/x.jpg", "pages/p.html", "themes/t/a.css"]);
        assert_eq!(got[0].size, 4);
        assert!(got[0].mtime_ns > 0);
    }

    #[test]
    fn walk_without_folders_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(walk(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn manifest_json_roundtrip() {
        let m = Manifest {
            format: Manifest::FORMAT,
            stamp: "20261212T090200Z".into(),
            version: "0.2.0".into(),
            encrypted: true,
            key_id: "0123456789abcdef".into(),
            snapshot: ObjRef {
                name: "snapshots/20261212T090200Z.db.gz.age".into(),
                size: 10,
                sha256: "ab".into(),
                db_size: Some(99),
            },
            packs: vec![ObjRef {
                name: "packs/20261212T090200Z-1.zip.age".into(),
                size: 5,
                sha256: "cd".into(),
                db_size: None,
            }],
            files: vec![FileEntry {
                path: "media/a.jpg".into(),
                size: 3,
                mtime_ns: -5,
                pack: 1,
            }],
            export: true,
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains(r#""export":true"#));
        assert_eq!(serde_json::from_str::<Manifest>(&json).unwrap(), m);
        // A backup manifest written before exports existed.
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value.as_object_mut().unwrap().remove("export");
        assert!(!serde_json::from_value::<Manifest>(value).unwrap().export);
        // `db_size` is optional on read.
        let old = r#"{"name":"n","size":1,"sha256":"x"}"#;
        assert_eq!(serde_json::from_str::<ObjRef>(old).unwrap().db_size, None);
    }
}
