//! Packs: stored (uncompressed) zip files of the data folders, and their
//! safe extraction.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::BackupError;
use super::crypt::Part;
use super::manifest::{FileEntry, ROOTS};

/// A pack is closed once it holds this many bytes of files.
pub const PACK_LIMIT: u64 = 256 * 1024 * 1024;

#[cfg(test)]
type StatHook = Box<dyn Fn(&Path)>;

#[cfg(test)]
thread_local! {
    /// Test hook: runs after the size is read and before the file is opened.
    static AFTER_STAT: std::cell::RefCell<Option<StatHook>> =
        const { std::cell::RefCell::new(None) };
}

fn zip_err(err: zip::result::ZipError) -> io::Error {
    match err {
        zip::result::ZipError::Io(err) => err,
        other => io::Error::other(other.to_string()),
    }
}

/// Builds one pack in a temporary file; [`PackBuilder::finish`] moves it into
/// place.
pub struct PackBuilder {
    data_dir: PathBuf,
    zip: ZipWriter<File>,
    part: Part,
    size: u64,
}

impl PackBuilder {
    /// `work_dir` holds the temporary file; use the folder of the final
    /// pack so that `finish` is a rename. One builder at a time per folder.
    pub fn new(data_dir: &Path, work_dir: &Path) -> io::Result<Self> {
        let part = Part::at(work_dir.join(".tmp-pack.part"));
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            zip: ZipWriter::new(part.create()?),
            part,
            size: 0,
        })
    }

    /// Stream `path` (relative to the data directory, as [`super::manifest::walk`]
    /// lists it) into the pack. `false` when the file vanished or its size
    /// changed while it was read; nothing of it stays in the pack. After an
    /// `Err` the builder must be dropped.
    pub fn add(&mut self, path: &str) -> io::Result<bool> {
        self.add_sized(path, None)
    }

    /// [`PackBuilder::add`] of a file the walk listed with `size`; `false`
    /// as well when its size is no longer `size`.
    pub fn add_walked(&mut self, path: &str, size: u64) -> io::Result<bool> {
        self.add_sized(path, Some(size))
    }

    fn add_sized(&mut self, path: &str, expect: Option<u64>) -> io::Result<bool> {
        debug_assert!(safe_entry_path(path).is_some());
        let full = self.data_dir.join(path);
        let want = match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.is_file() && expect.is_some_and(|size| size != meta.len()) => {
                return Ok(false);
            }
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => return Ok(false),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        #[cfg(test)]
        AFTER_STAT.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook(&full);
            }
        });
        // No symlinks: a file swapped for one since the stat counts as gone.
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = match File::options()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&full)
        {
            Ok(file) => file,
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    || err.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) =>
            {
                return Ok(false);
            }
            Err(err) => return Err(err),
        };
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(want >= u32::MAX as u64);
        self.zip.start_file(path, options).map_err(zip_err)?;
        // One byte more than expected shows growth without reading it all.
        let copied = io::copy(&mut (&mut file).take(want + 1), &mut self.zip)?;
        if copied != want {
            self.zip.abort_file().map_err(zip_err)?;
            return Ok(false);
        }
        self.size += want;
        Ok(true)
    }

    /// Bytes of files added so far.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Close the archive and move it to `dst`.
    pub fn finish(self, dst: &Path) -> io::Result<()> {
        let Self { zip, part, .. } = self;
        let mut file = zip.finish().map_err(zip_err)?;
        file.flush()?;
        file.sync_all()?;
        part.commit(dst)
    }
}

/// `name` as a path under the data directory, or `None` unless it is
/// relative, has no empty, `.` or `..` part and starts in `media`, `pages` or
/// `themes`.
pub fn safe_entry_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['\\', '\0']) {
        return None;
    }
    let mut parts = name.split('/');
    let first = parts.next()?;
    if !ROOTS.contains(&first) {
        return None;
    }
    let mut out = PathBuf::from(first);
    let mut rest = 0;
    for part in parts {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        out.push(part);
        rest += 1;
    }
    (rest > 0).then_some(out)
}

fn set_mtime(path: &Path, mtime_ns: i64) -> io::Result<()> {
    use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
    let ts = Timespec {
        tv_sec: mtime_ns.div_euclid(1_000_000_000),
        tv_nsec: mtime_ns.rem_euclid(1_000_000_000),
    };
    utimensat(
        CWD,
        path,
        &Timestamps {
            last_access: ts,
            last_modification: ts,
        },
        AtFlags::empty(),
    )?;
    Ok(())
}

/// Write the entries of `pack` under `data_dir`; returns how many files were
/// written. `want` (keyed by path) must hold only the manifest entries of
/// this pack: each must be in the pack, else the pack fails with `Integrity`
/// naming the first missing path. Pack entries not in `want` are skipped.
/// Before anything is written every name is checked: an unsafe or duplicate
/// name, or a missing file, fails the whole pack. Each file goes through a
/// temporary file and a rename; a size different from the manifest's is an
/// integrity error, and never more than that size plus one byte is read.
pub fn extract(
    pack: &Path,
    data_dir: &Path,
    want: &HashMap<String, FileEntry>,
) -> Result<u64, BackupError> {
    let unreadable =
        |err: zip::result::ZipError| BackupError::Integrity(format!("unreadable pack: {err}"));
    let mut archive = ZipArchive::new(File::open(pack)?).map_err(unreadable)?;
    // The zip crate folds duplicate names into one entry, so ask it.
    if archive.has_duplicate_names() {
        return Err(BackupError::Integrity("a name is in the pack twice".into()));
    }
    let mut todo = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(unreadable)?;
        let name = String::from_utf8_lossy(entry.name_raw()).into_owned();
        if safe_entry_path(&name).is_none() {
            return Err(BackupError::Integrity("unsafe name in a pack".into()));
        }
        if !seen.insert(name.clone()) {
            return Err(BackupError::Integrity(format!(
                "{name} is in the pack twice"
            )));
        }
        if let Some(meta) = want.get(&name) {
            if entry.size() != meta.size {
                return Err(BackupError::Integrity(format!(
                    "{name} has {} bytes, expected {}",
                    entry.size(),
                    meta.size
                )));
            }
            todo.push((i, name));
        }
    }
    if let Some(missing) = want.keys().filter(|p| !seen.contains(*p)).min() {
        return Err(BackupError::Integrity(format!(
            "{missing} is not in the pack"
        )));
    }
    let mut written = 0;
    for (i, name) in todo {
        let meta = &want[&name];
        let rel = safe_entry_path(&name).expect("checked above");
        let dest = data_dir.join(rel);
        let parent = dest.parent().expect("has a root folder");
        std::fs::create_dir_all(parent)?;
        let mut entry = archive.by_index(i).map_err(unreadable)?;
        let file_name = dest.file_name().expect("has a name").to_string_lossy();
        let part = Part::at(parent.join(format!(".tmp-restore-{file_name}")));
        let mut tmp = part.create()?;
        let copied = io::copy(&mut (&mut entry).take(meta.size + 1), &mut tmp).map_err(|err| {
            match err.kind() {
                io::ErrorKind::StorageFull => BackupError::DiskFull,
                _ => BackupError::Integrity(format!("bad pack entry: {err}")),
            }
        })?;
        if copied != meta.size {
            return Err(BackupError::Integrity(format!(
                "{name} has {copied} bytes, expected {}",
                meta.size
            )));
        }
        tmp.sync_all()?;
        set_mtime(part.path(), meta.mtime_ns)?;
        part.commit(&dest)?;
        written += 1;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt as _;

    fn entry(path: &str, size: u64, mtime_ns: i64) -> FileEntry {
        FileEntry {
            path: path.into(),
            size,
            mtime_ns,
            pack: 1,
        }
    }

    fn write(root: &Path, path: &str, body: &[u8]) {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn pack_roundtrip_sets_mtime() {
        let src = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        write(src.path(), "media/ab/x.jpg", b"jpeg bytes");
        write(src.path(), "pages/p.html", b"<p>hi</p>");
        write(src.path(), "themes/t/skip.css", b"skipped");
        let mut b = PackBuilder::new(src.path(), out.path()).unwrap();
        assert!(b.add("media/ab/x.jpg").unwrap());
        assert!(b.add("pages/p.html").unwrap());
        assert!(b.add("themes/t/skip.css").unwrap());
        assert!(!b.add("media/gone.jpg").unwrap());
        assert_eq!(b.size(), 10 + 9 + 7);
        let pack = out.path().join("pack.zip");
        b.finish(&pack).unwrap();

        let dest = tempfile::tempdir().unwrap();
        let want = HashMap::from([
            (
                "media/ab/x.jpg".to_string(),
                entry("media/ab/x.jpg", 10, 1_600_000_000_123_456_789),
            ),
            (
                "pages/p.html".to_string(),
                entry("pages/p.html", 9, 1_500_000_000_000_000_000),
            ),
        ]);
        assert_eq!(extract(&pack, dest.path(), &want).unwrap(), 2);
        let x = dest.path().join("media/ab/x.jpg");
        assert_eq!(std::fs::read(&x).unwrap(), b"jpeg bytes");
        let meta = std::fs::metadata(&x).unwrap();
        assert_eq!(
            (meta.mtime(), meta.mtime_nsec()),
            (1_600_000_000, 123_456_789)
        );
        assert!(!dest.path().join("themes").exists());
        // No temp files are left.
        let left: Vec<_> = std::fs::read_dir(dest.path().join("pages"))
            .unwrap()
            .collect();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn pack_drops_file_that_changes_size() {
        let src = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        write(src.path(), "media/grow.bin", b"12345");
        write(src.path(), "media/shrink.bin", b"12345");
        write(src.path(), "media/ok.bin", b"fine");
        let mut b = PackBuilder::new(src.path(), out.path()).unwrap();
        AFTER_STAT.with(|h| {
            *h.borrow_mut() = Some(Box::new(|p: &Path| {
                match p.file_name().unwrap().to_str().unwrap() {
                    "grow.bin" => std::fs::write(p, b"1234567890").unwrap(),
                    "shrink.bin" => std::fs::write(p, b"12").unwrap(),
                    _ => {}
                }
            }));
        });
        assert!(!b.add("media/grow.bin").unwrap());
        assert!(!b.add("media/shrink.bin").unwrap());
        assert!(b.add("media/ok.bin").unwrap());
        AFTER_STAT.with(|h| *h.borrow_mut() = None);
        assert_eq!(b.size(), 4);
        let pack = out.path().join("p.zip");
        b.finish(&pack).unwrap();

        let archive = ZipArchive::new(File::open(&pack).unwrap()).unwrap();
        assert_eq!(
            archive
                .file_names()
                .map(|n| n.unwrap().into_owned())
                .collect::<Vec<_>>(),
            ["media/ok.bin"]
        );
        // Entries are stored.
        let mut archive = archive;
        assert_eq!(
            archive.by_index(0).unwrap().compression(),
            CompressionMethod::Stored
        );
    }

    #[test]
    fn safe_entry_path_cases() {
        assert_eq!(
            safe_entry_path("media/ab/x.jpg"),
            Some(PathBuf::from("media/ab/x.jpg"))
        );
        assert!(safe_entry_path("themes/t/a.css").is_some());
        // A colon inside a folder name is only a name on Unix; accepted.
        assert!(safe_entry_path("media/C:/x").is_some());
        for bad in [
            "../x",
            "/etc/x",
            "media/../secrets/x",
            "secrets/drive.json",
            "pages/./../x",
            "pages/./x",
            "media//x",
            "media",
            "media/",
            "",
            "media\\x",
            "media\\..\\x",
            "C:/x",
            "C:\\x",
            "media/x\0y",
            "featherpost.db",
        ] {
            assert_eq!(safe_entry_path(bad), None, "{bad:?}");
        }
    }

    fn raw_pack(path: &Path, entries: &[(&str, &[u8])]) {
        let mut w = ZipWriter::new(File::create(path).unwrap());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, body) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(body).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn extract_unsafe_name_fails_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("p.zip");
        raw_pack(
            &pack,
            &[("media/a.jpg", b"ok"), ("media/../secrets/x", b"bad")],
        );
        let dest = dir.path().join("data");
        std::fs::create_dir(&dest).unwrap();
        let want = HashMap::from([("media/a.jpg".to_string(), entry("media/a.jpg", 2, 0))]);
        let err = extract(&pack, &dest, &want).unwrap_err();
        assert_eq!(err.code(), "integrity");
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
        assert!(!dir.path().join("secrets").exists());
    }

    #[test]
    fn extract_size_mismatch_is_integrity_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("p.zip");
        raw_pack(&pack, &[("media/a.jpg", b"abc")]);
        let dest = dir.path().join("data");
        let want = HashMap::from([("media/a.jpg".to_string(), entry("media/a.jpg", 99, 0))]);
        let err = extract(&pack, &dest, &want).unwrap_err();
        assert_eq!(err.code(), "integrity");
        assert!(!dest.exists());
    }

    #[test]
    fn extract_entry_larger_than_manifest_is_integrity() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("p.zip");
        raw_pack(&pack, &[("media/a.jpg", b"abcdef")]);
        let dest = dir.path().join("data");
        let want = HashMap::from([("media/a.jpg".to_string(), entry("media/a.jpg", 3, 0))]);
        let err = extract(&pack, &dest, &want).unwrap_err();
        assert_eq!(err.code(), "integrity");
        assert!(!dest.exists());
    }

    #[test]
    fn extract_missing_entry_fails_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("p.zip");
        raw_pack(&pack, &[("media/a.jpg", b"ok")]);
        let dest = dir.path().join("data");
        let want = HashMap::from([
            ("media/a.jpg".to_string(), entry("media/a.jpg", 2, 0)),
            ("media/b.jpg".to_string(), entry("media/b.jpg", 2, 0)),
        ]);
        let err = extract(&pack, &dest, &want).unwrap_err();
        assert_eq!(err.code(), "integrity");
        assert!(err.to_string().contains("media/b.jpg"));
        assert!(!dest.exists());
    }

    #[test]
    fn extract_duplicate_entry_is_integrity() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("p.zip");
        // The zip writer refuses duplicates, so patch the second name.
        raw_pack(&pack, &[("media/a.jpg", b"one"), ("media/b.jpg", b"two")]);
        let mut bytes = std::fs::read(&pack).unwrap();
        let needle = b"media/b.jpg";
        let mut at = 0;
        while let Some(pos) = bytes[at..].windows(needle.len()).position(|w| w == needle) {
            bytes[at + pos + 6] = b'a';
            at += pos + needle.len();
        }
        std::fs::write(&pack, bytes).unwrap();
        let dest = dir.path().join("data");
        let want = HashMap::from([("media/a.jpg".to_string(), entry("media/a.jpg", 3, 0))]);
        let err = extract(&pack, &dest, &want).unwrap_err();
        assert_eq!(err.code(), "integrity");
        assert!(!dest.exists());
    }

    #[test]
    fn add_does_not_follow_a_symlink_swapped_in() {
        let src = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        write(src.path(), "media/a.bin", b"real");
        write(src.path(), "secret.txt", b"secret!");
        let mut b = PackBuilder::new(src.path(), out.path()).unwrap();
        AFTER_STAT.with(|h| {
            *h.borrow_mut() = Some(Box::new(|p: &Path| {
                std::fs::remove_file(p).unwrap();
                std::os::unix::fs::symlink(p.parent().unwrap().join("../secret.txt"), p).unwrap();
            }));
        });
        assert!(!b.add("media/a.bin").unwrap());
        AFTER_STAT.with(|h| *h.borrow_mut() = None);
        assert_eq!(b.size(), 0);
    }
}
