//! Safe zip extraction, shared by theme uploads and later by bundle imports.
//!
//! The archive is read into memory. Nothing is written to disk here, so a
//! hostile archive cannot escape a directory: every path is checked and
//! returned as data. Sizes are counted while inflating, never taken from the
//! headers alone.

use std::collections::HashSet;
use std::io::Read;

use bytes::Bytes;
use unicode_normalization::UnicodeNormalization;

/// Caps applied to one archive; the caller chooses them.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Most entries (files and folders) the archive may hold.
    pub max_entries: usize,
    /// Most uncompressed bytes in total.
    pub max_total_bytes: u64,
    /// Largest uncompressed / compressed size ratio of any one entry.
    pub max_ratio: u64,
}

/// One extracted file.
#[derive(Debug)]
pub struct Entry {
    /// NFC-normalised, `/`-separated, with a shared top folder stripped.
    pub path: String,
    pub bytes: Bytes,
}

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("not a zip file")]
    NotZip,
    #[error("too many entries")]
    TooManyEntries,
    #[error("archive too large when unpacked")]
    TooLarge,
    #[error("compression ratio too high: {0}")]
    Ratio(String),
    #[error("unsafe path: {0}")]
    UnsafePath(String),
    #[error("link or special file: {0}")]
    Link(String),
    #[error("duplicate path: {0}")]
    Duplicate(String),
}

impl ArchiveError {
    /// Catalog key of the message to show.
    pub fn key(&self) -> &'static str {
        match self {
            Self::NotZip => "error.zip_not_zip",
            Self::TooManyEntries => "error.zip_too_many",
            Self::TooLarge => "error.zip_too_large",
            Self::Ratio(_) => "error.zip_ratio",
            Self::UnsafePath(_) => "error.zip_unsafe_path",
            Self::Link(_) => "error.zip_link",
            Self::Duplicate(_) => "error.zip_duplicate",
        }
    }

    /// The offending path, when the error names one.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Ratio(p) | Self::UnsafePath(p) | Self::Link(p) | Self::Duplicate(p) => Some(p),
            _ => None,
        }
    }
}

/// Reads every file of a zip into memory, enforcing `limits`.
///
/// Refused: paths that are absolute, hold `..`, `.`, empty segments, `\\`,
/// NUL or a drive letter; symlinks and other special files; paths that
/// collide after NFC normalisation. `__MACOSX/` and `.DS_Store` entries are
/// dropped. Folders are skipped. When every remaining file sits under one
/// top-level folder, that folder is stripped.
pub fn read_zip(zip: &[u8], limits: &Limits) -> Result<Vec<Entry>, ArchiveError> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|_| ArchiveError::NotZip)?;
    if archive.len() > limits.max_entries {
        return Err(ArchiveError::TooManyEntries);
    }

    let mut seen = HashSet::new();
    let mut files: Vec<Entry> = Vec::new();
    let mut total: u64 = 0;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|_| ArchiveError::NotZip)?;
        let raw = file
            .name()
            .map_err(|_| ArchiveError::UnsafePath(format!("entry {i}")))?
            .into_owned();
        let is_dir = file.is_dir();
        let name = raw.strip_suffix('/').unwrap_or(&raw);
        check_path(name).map_err(|()| ArchiveError::UnsafePath(raw.clone()))?;
        let path: String = name.nfc().collect();

        if is_junk(&path) {
            continue;
        }
        // Only regular files and folders: no symlinks, devices, sockets.
        if let Some(mode) = file.unix_mode()
            && !matches!(mode & 0o170000, 0 | 0o100000 | 0o040000)
        {
            return Err(ArchiveError::Link(path));
        }
        if is_dir {
            continue;
        }
        if !seen.insert(path.clone()) {
            return Err(ArchiveError::Duplicate(path));
        }

        // Count what is really inflated; stop one byte past the first cap hit.
        let cap_total = limits.max_total_bytes - total;
        let cap_ratio = limits
            .max_ratio
            .saturating_mul(file.compressed_size().max(1));
        let mut data = Vec::new();
        (&mut file)
            .take(cap_total.min(cap_ratio).saturating_add(1))
            .read_to_end(&mut data)
            .map_err(|_| ArchiveError::NotZip)?;
        let n = data.len() as u64;
        if n > cap_ratio {
            return Err(ArchiveError::Ratio(path));
        }
        if n > cap_total {
            return Err(ArchiveError::TooLarge);
        }
        total += n;
        files.push(Entry {
            path,
            bytes: Bytes::from(data),
        });
    }

    strip_top_folder(&mut files);
    Ok(files)
}

/// Rejects a name that could point outside the extraction root.
fn check_path(name: &str) -> Result<(), ()> {
    if name.is_empty() || name.contains(['\\', '\0']) {
        return Err(());
    }
    for (i, seg) in name.split('/').enumerate() {
        let drive = i == 0 && seg.as_bytes().get(1) == Some(&b':');
        if seg.is_empty() || seg == "." || seg == ".." || drive {
            return Err(());
        }
    }
    Ok(())
}

fn is_junk(path: &str) -> bool {
    path == "__MACOSX"
        || path.starts_with("__MACOSX/")
        || path.rsplit('/').next() == Some(".DS_Store")
}

/// Removes the first segment when all files share one folder.
fn strip_top_folder(files: &mut [Entry]) {
    let Some(first) = files
        .first()
        .and_then(|e| e.path.split_once('/'))
        .map(|(t, _)| t.to_owned())
    else {
        return;
    };
    let shared = files
        .iter()
        .all(|e| e.path.split_once('/').is_some_and(|(t, _)| t == first));
    if shared {
        for e in files {
            e.path.drain(..first.len() + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    const LIMITS: Limits = Limits {
        max_entries: 500,
        max_total_bytes: 50 * 1024 * 1024,
        max_ratio: 100,
    };

    fn opts() -> SimpleFileOptions {
        SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)
    }

    fn build(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            w.start_file(*name, opts()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn paths(entries: &[Entry]) -> Vec<&str> {
        let mut p: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        p.sort();
        p
    }

    fn err(zip: &[u8], limits: &Limits) -> ArchiveError {
        read_zip(zip, limits).expect_err("expected an error")
    }

    #[test]
    fn plain_files_are_read() {
        let z = build(&[("theme.toml", b"a"), ("templates/base.html", b"bb")]);
        let e = read_zip(&z, &LIMITS).unwrap();
        assert_eq!(paths(&e), ["templates/base.html", "theme.toml"]);
        let base = e.iter().find(|e| e.path == "templates/base.html").unwrap();
        assert_eq!(&base.bytes[..], b"bb");
    }

    #[test]
    fn shared_top_folder_is_stripped() {
        let z = build(&[("mytheme/theme.toml", b"a"), ("mytheme/assets/a.css", b"b")]);
        let e = read_zip(&z, &LIMITS).unwrap();
        assert_eq!(paths(&e), ["assets/a.css", "theme.toml"]);
    }

    #[test]
    fn top_folder_kept_when_not_shared() {
        let z = build(&[("a/x.txt", b"1"), ("b/y.txt", b"2")]);
        assert_eq!(
            paths(&read_zip(&z, &LIMITS).unwrap()),
            ["a/x.txt", "b/y.txt"]
        );
    }

    #[test]
    fn directories_are_skipped() {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        w.add_directory("assets/", opts()).unwrap();
        w.start_file("assets/a.css", opts()).unwrap();
        w.write_all(b"x").unwrap();
        let z = w.finish().unwrap().into_inner();
        assert_eq!(paths(&read_zip(&z, &LIMITS).unwrap()), ["a.css"]);
    }

    #[test]
    fn unsafe_paths_are_refused() {
        for name in ["../x", "a/../../x", "/abs", "a\\b", "a/./b", "a//b", "a\0b"] {
            let z = build(&[("ok.txt", b"1"), (name, b"x")]);
            assert!(
                matches!(err(&z, &LIMITS), ArchiveError::UnsafePath(_)),
                "{name:?}"
            );
        }
    }

    #[test]
    fn unsafe_error_names_the_path() {
        let z = build(&[("../evil", b"x")]);
        let e = err(&z, &LIMITS);
        assert_eq!(e.path(), Some("../evil"));
        assert_eq!(e.key(), "error.zip_unsafe_path");
    }

    /// Rewrites the Unix mode of the central-directory entry named `name`.
    fn set_mode(zip: &mut [u8], name: &str, mode: u32) {
        let at = zip
            .windows(4 + 42 + name.len())
            .position(|w| w.starts_with(b"PK\x01\x02") && &w[46..] == name.as_bytes())
            .expect("central directory entry");
        // Version made by: host system 3 = Unix; external attributes at 38.
        zip[at + 5] = 3;
        zip[at + 38..at + 42].copy_from_slice(&(mode << 16).to_le_bytes());
    }

    #[test]
    fn symlink_and_device_entries_are_refused() {
        for mode in [0o120777, 0o020666, 0o140755] {
            let mut z = build(&[("ok.txt", b"1"), ("link", b"/etc/passwd")]);
            set_mode(&mut z, "link", mode);
            let e = err(&z, &LIMITS);
            assert!(
                matches!(e, ArchiveError::Link(ref p) if p == "link"),
                "{mode:o}: {e:?}"
            );
        }
    }

    #[test]
    fn regular_unix_mode_is_accepted() {
        let mut z = build(&[("a.txt", b"1")]);
        set_mode(&mut z, "a.txt", 0o100644);
        assert_eq!(paths(&read_zip(&z, &LIMITS).unwrap()), ["a.txt"]);
    }

    #[test]
    fn too_many_entries_refused() {
        let files: Vec<(String, Vec<u8>)> = (0..501)
            .map(|i| (format!("f{i}.txt"), vec![b'a']))
            .collect();
        let refs: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_slice()))
            .collect();
        let z = build(&refs);
        assert!(matches!(err(&z, &LIMITS), ArchiveError::TooManyEntries));
    }

    #[test]
    fn ratio_bomb_refused() {
        let z = build(&[("zeros.txt", &vec![0u8; 1024 * 1024])]);
        let e = err(&z, &LIMITS);
        assert!(
            matches!(e, ArchiveError::Ratio(ref p) if p == "zeros.txt"),
            "{e:?}"
        );
    }

    #[test]
    fn total_size_limit_refused() {
        let limits = Limits {
            max_total_bytes: 1000,
            ..LIMITS
        };
        let noise: Vec<u8> = (0..600u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        let z = build(&[("a.bin", &noise), ("b.bin", &noise)]);
        assert!(matches!(err(&z, &limits), ArchiveError::TooLarge));
    }

    #[test]
    fn duplicate_after_nfc_refused() {
        // "é" precomposed vs "e" + combining acute.
        let z = build(&[("caf\u{e9}.txt", b"1"), ("cafe\u{301}.txt", b"2")]);
        assert!(matches!(err(&z, &LIMITS), ArchiveError::Duplicate(_)));
    }

    #[test]
    fn paths_are_nfc() {
        let z = build(&[("cafe\u{301}.txt", b"1")]);
        assert_eq!(paths(&read_zip(&z, &LIMITS).unwrap()), ["caf\u{e9}.txt"]);
    }

    #[test]
    fn macos_junk_is_ignored() {
        let z = build(&[
            ("theme.toml", b"a"),
            ("__MACOSX/._theme.toml", b"junk"),
            (".DS_Store", b"junk"),
            ("assets/.DS_Store", b"junk"),
        ]);
        assert_eq!(paths(&read_zip(&z, &LIMITS).unwrap()), ["theme.toml"]);
    }

    #[test]
    fn junk_does_not_defeat_top_folder_strip() {
        let z = build(&[("t/theme.toml", b"a"), ("__MACOSX/t/._theme.toml", b"j")]);
        assert_eq!(paths(&read_zip(&z, &LIMITS).unwrap()), ["theme.toml"]);
    }

    #[test]
    fn non_zip_bytes_refused() {
        assert!(matches!(
            err(b"hello, definitely not a zip", &LIMITS),
            ArchiveError::NotZip
        ));
        assert!(matches!(err(b"", &LIMITS), ArchiveError::NotZip));
    }
}
