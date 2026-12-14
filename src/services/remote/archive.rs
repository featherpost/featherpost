//! A downloaded copy (`featherpost-<stamp>.zip`) read as a [`Remote`], so
//! `fpost restore --file` runs the same restore and check as a backup at a
//! destination. Read-only: `put` and `delete` are errors.
//!
//! The zip's central directory is read once, by [`ArchiveRemote::open`];
//! each `get` opens the file again, so the remote holds no open reader and
//! stays `Send + Sync`. An export writes every entry stored (uncompressed),
//! so a compressed entry is refused before anything is read: inflating it
//! could write far more than the file holds. A stored entry is copied as it
//! is, without the zip reader's CRC check: the restore compares every
//! object with the manifest's size and SHA-256, and that error names what
//! is damaged.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use zip::CompressionMethod;
use zip::ZipArchive;
use zip::result::ZipError;

use super::{BackupError, Remote, RemoteEntry};
use crate::services::digest::HashWriter;
use crate::services::part_file::Part;

/// What `open` says of a file that is not a copy this blog made.
pub const NOT_AN_EXPORT: &str = "not a Featherpost export";

/// A downloaded copy, opened read-only.
pub struct ArchiveRemote {
    path: PathBuf,
    entries: Vec<RemoteEntry>,
}

impl ArchiveRemote {
    /// Read the zip's entry list. A file that is not a zip (a truncated
    /// download has no central directory), a zip without a manifest, or one
    /// with a compressed entry, is refused with [`NOT_AN_EXPORT`].
    pub fn open(path: &Path) -> Result<Self, BackupError> {
        let file = File::open(path)
            .map_err(|err| BackupError::Io(format!("cannot open {}: {err}", path.display())))?;
        let zip = ZipArchive::new(file).map_err(|err| match err {
            ZipError::Io(err) if err.kind() != io::ErrorKind::UnexpectedEof => {
                BackupError::Io(format!("cannot read {}: {err}", path.display()))
            }
            _ => not_an_export(),
        })?;
        let mut entries = Vec::new();
        for i in 0..zip.len() {
            let data = zip.by_index_data(i).map_err(|_| not_an_export())?;
            if data.is_dir() {
                continue;
            }
            let name = data.name().map_err(|_| not_an_export())?.into_owned();
            if data.compression() != CompressionMethod::Stored {
                return Err(compressed(&name));
            }
            entries.push(RemoteEntry {
                name,
                size: data.size(),
                id: None,
            });
        }
        if !entries.iter().any(|e| e.name.starts_with("manifests/")) {
            return Err(not_an_export());
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Self {
            path: path.to_path_buf(),
            entries,
        })
    }

    /// Copy entry `name` into `out`.
    fn copy_to(&self, name: &str, out: &mut dyn Write) -> Result<(), BackupError> {
        if !self.entries.iter().any(|e| e.name == name) {
            return Err(BackupError::PackMissing);
        }
        let file = File::open(&self.path)?;
        let mut zip = ZipArchive::new(file).map_err(|_| not_an_export())?;
        let index = zip.index_for_name(name).ok_or(BackupError::PackMissing)?;
        // Checked by `open` too; the file is opened again here.
        if zip
            .by_index_data(index)
            .map_err(|_| not_an_export())?
            .compression()
            != CompressionMethod::Stored
        {
            return Err(compressed(name));
        }
        let mut entry = zip
            .by_index_raw(index)
            .map_err(|err| damaged(name, &err.to_string()))?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match entry.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                    return Err(damaged(name, &err.to_string()));
                }
                Err(err) => return Err(err.into()),
            };
            out.write_all(&buf[..n])?;
        }
    }
}

fn not_an_export() -> BackupError {
    BackupError::Integrity(NOT_AN_EXPORT.into())
}

fn compressed(name: &str) -> BackupError {
    BackupError::Integrity(format!(
        "{NOT_AN_EXPORT}: {name} is compressed, but a copy stores every entry uncompressed"
    ))
}

fn damaged(name: &str, why: &str) -> BackupError {
    BackupError::Integrity(format!("{name} is damaged in the file: {why}"))
}

fn read_only() -> BackupError {
    BackupError::Remote("read-only".into())
}

impl Remote for ArchiveRemote {
    fn kind(&self) -> &'static str {
        "file"
    }

    fn place(&self) -> String {
        "file".into()
    }

    fn put(
        &self,
        _name: &str,
        _file: &Path,
        _size: u64,
        _sha256: &str,
    ) -> Result<Option<String>, BackupError> {
        Err(read_only())
    }

    fn get(&self, name: &str, _id: Option<&str>, to: &Path) -> Result<(), BackupError> {
        // The target may not exist yet; it is written below.
        let _ = std::fs::remove_file(to);
        let mut part_name = to.as_os_str().to_owned();
        part_name.push(".part");
        let part = Part::at(PathBuf::from(part_name));
        let mut out = io::BufWriter::new(part.create()?);
        self.copy_to(name, &mut out)?;
        out.into_inner()
            .map_err(|err| err.into_error())?
            .sync_all()?;
        part.commit(to)?;
        Ok(())
    }

    fn get_hashed(&self, name: &str, _id: Option<&str>) -> Result<(u64, String), BackupError> {
        let mut sink = HashWriter::sink();
        self.copy_to(name, &mut sink)?;
        Ok(sink.finish())
    }

    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, BackupError> {
        Ok(self
            .entries
            .iter()
            .filter(|e| e.name.starts_with(prefix))
            .cloned()
            .collect())
    }

    fn delete(&self, _name: &str, _id: Option<&str>) -> Result<(), BackupError> {
        Err(read_only())
    }
}

#[cfg(test)]
mod tests {
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn zip_file(dir: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
        let stored: Vec<_> = entries
            .iter()
            .map(|(name, body)| (*name, *body, CompressionMethod::Stored))
            .collect();
        zip_file_with(dir, &stored)
    }

    fn zip_file_with(dir: &Path, entries: &[(&str, &[u8], CompressionMethod)]) -> PathBuf {
        let path = dir.join("copy.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        for (name, body, method) in entries {
            let options = SimpleFileOptions::default().compression_method(*method);
            zip.start_file(*name, options).unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn lists_and_reads_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = zip_file(
            dir.path(),
            &[
                ("packs/a.zip", b"0123456789"),
                ("manifests/x.json.gz", b"manifest"),
            ],
        );
        let remote = ArchiveRemote::open(&path).unwrap();
        assert_eq!(remote.kind(), "file");
        assert_eq!(remote.place(), "file");
        assert_eq!(
            remote.list("").unwrap(),
            vec![
                RemoteEntry {
                    name: "manifests/x.json.gz".into(),
                    size: 8,
                    id: None
                },
                RemoteEntry {
                    name: "packs/a.zip".into(),
                    size: 10,
                    id: None
                },
            ]
        );
        assert_eq!(remote.list("packs/").unwrap().len(), 1);

        let to = dir.path().join("got");
        remote.get("packs/a.zip", None, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"0123456789");
        assert_eq!(
            remote.get_hashed("packs/a.zip", None).unwrap(),
            crate::services::digest::sha256_file(&to).unwrap()
        );

        assert_eq!(
            remote.get("packs/b.zip", None, &to).unwrap_err().code(),
            "pack_missing"
        );
        assert_eq!(
            remote.get_hashed("packs/b.zip", None).unwrap_err().code(),
            "pack_missing"
        );
        let err = remote.put("packs/c.zip", &to, 10, "sha").unwrap_err();
        assert!(matches!(&err, BackupError::Remote(t) if t == "read-only"));
        let err = remote.delete("packs/a.zip", None).unwrap_err();
        assert!(matches!(&err, BackupError::Remote(t) if t == "read-only"));
    }

    #[test]
    fn not_a_zip_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, b"just some text, not a zip at all").unwrap();
        let err = ArchiveRemote::open(&path).err().unwrap();
        assert!(err.to_string().contains(NOT_AN_EXPORT), "{err}");
        assert!(
            err.to_string()
                .contains("integrity check failed: not a Featherpost export")
        );
    }

    #[test]
    fn zip_without_manifest_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = zip_file(dir.path(), &[("packs/a.zip", b"0123456789")]);
        let err = ArchiveRemote::open(&path).err().unwrap();
        assert!(err.to_string().contains(NOT_AN_EXPORT), "{err}");
    }

    #[test]
    fn compressed_entry_refused_before_reading() {
        let dir = tempfile::tempdir().unwrap();
        let path = zip_file_with(
            dir.path(),
            &[
                (
                    "manifests/x.json.gz",
                    b"manifest",
                    CompressionMethod::Stored,
                ),
                ("packs/a.zip", &[0u8; 4096], CompressionMethod::Deflated),
            ],
        );
        let err = ArchiveRemote::open(&path).err().unwrap();
        assert_eq!(err.code(), "integrity");
        let text = err.to_string();
        assert!(text.contains(NOT_AN_EXPORT), "{text}");
        assert!(text.contains("packs/a.zip"), "{text}");
        assert!(text.contains("compressed"), "{text}");
    }
}
