//! Safe zip extraction, shared by theme uploads, imports and HTML posts.
//!
//! Nothing is written to disk here, so a hostile archive cannot escape a
//! directory: every path is checked and handed out as data, with the bytes
//! either collected in memory (`read_zip`) or streamed to a visitor one file
//! at a time (`visit_zip`); `list_zip` only names the files. Sizes are
//! counted while inflating, never taken from the headers alone.

use std::collections::HashSet;
use std::io::{Read, Seek};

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
    /// A file whose path is also the folder of another file (`a` and `a/b`).
    #[error("both a file and a folder: {0}")]
    FileFolder(String),
}

impl ArchiveError {
    /// Stable code of the error, e.g. `zip_not_zip`. The server maps it
    /// to the admin catalog key `error.<code>`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotZip => "zip_not_zip",
            Self::TooManyEntries => "zip_too_many",
            Self::TooLarge => "zip_too_large",
            Self::Ratio(_) => "zip_ratio",
            Self::UnsafePath(_) => "zip_unsafe_path",
            Self::Link(_) => "zip_link",
            Self::Duplicate(_) => "zip_duplicate",
            Self::FileFolder(_) => "zip_file_folder",
        }
    }

    /// The offending path, when the error names one.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Ratio(p)
            | Self::UnsafePath(p)
            | Self::Link(p)
            | Self::Duplicate(p)
            | Self::FileFolder(p) => Some(p),
            _ => None,
        }
    }
}

/// Reads every file of a zip into memory, enforcing `limits`: [`visit_zip`]
/// with a visitor that keeps each file's bytes.
pub fn read_zip(zip: &[u8], limits: &Limits) -> Result<Vec<Entry>, ArchiveError> {
    let mut files = Vec::new();
    visit_zip(std::io::Cursor::new(zip), limits, |path, reader| {
        let mut data = Vec::new();
        // A read error is reported by `visit_zip` itself (cap hit or broken
        // data), so it is ignored here.
        let _ = reader.read_to_end(&mut data);
        files.push(Entry {
            path: path.to_string(),
            bytes: Bytes::from(data),
        });
        Ok::<(), ArchiveError>(())
    })?;
    Ok(files)
}

/// The paths of the files a zip holds, as [`visit_zip`] would hand them
/// out (same checks, junk dropped, shared top folder stripped, archive
/// order), read from the central directory only: nothing is inflated, so
/// the size and ratio caps are not checked here.
pub fn list_zip<R: Read + Seek>(source: R, limits: &Limits) -> Result<Vec<String>, ArchiveError> {
    let mut archive = open(source, limits)?;
    let (files, strip) = scan(&mut archive)?;
    Ok(files
        .into_iter()
        .map(|(_, p)| p[strip..].to_string())
        .collect())
}

/// Walks the files of a zip one at a time, enforcing `limits`, and hands
/// each to `visit` with a reader of its inflated bytes. Nothing but the
/// current read buffer is held, so the caller decides where the bytes go.
/// `source` is the whole zip: bytes in memory (`Cursor`) or a file.
///
/// Refused: paths that are absolute, hold `..`, `.`, empty segments, `\\`,
/// NUL or a drive letter; symlinks and other special files; paths that
/// collide after NFC normalisation; a file whose path is also the folder of
/// another file (`a` and `a/b`). `__MACOSX/` and `.DS_Store` entries are
/// dropped. Folders are skipped. When every remaining file sits under one
/// top-level folder, that folder is stripped. Paths are checked from the
/// central directory before any file is inflated.
///
/// Sizes are counted as the bytes are inflated: the reader gives at most one
/// byte past a cap, then fails, and the file is refused with
/// [`ArchiveError::Ratio`] or [`ArchiveError::TooLarge`] (even if `visit`
/// returned an error of its own). A file `visit` does not read to the end
/// is still inflated and counted. An error from `visit` stops the walk.
pub fn visit_zip<R, E, F>(source: R, limits: &Limits, visit: F) -> Result<(), E>
where
    R: Read + Seek,
    E: From<ArchiveError>,
    F: FnMut(&str, &mut dyn Read) -> Result<(), E>,
{
    visit_zip_kept(source, limits, |_: &str| true, visit)
}

/// [`visit_zip`] for the files `keep` accepts (it sees every file's shown
/// path, after the path checks): the others are neither inflated nor
/// counted, so their sizes and ratios do not matter.
pub fn visit_zip_kept<R, E, K, F>(
    source: R,
    limits: &Limits,
    mut keep: K,
    mut visit: F,
) -> Result<(), E>
where
    R: Read + Seek,
    E: From<ArchiveError>,
    K: FnMut(&str) -> bool,
    F: FnMut(&str, &mut dyn Read) -> Result<(), E>,
{
    let mut archive = open(source, limits)?;
    let (files, strip) = scan(&mut archive)?;

    // Pass 2: inflate each kept file into `visit`, counting what really
    // comes out.
    let mut total: u64 = 0;
    for (i, path) in &files {
        if !keep(&path[strip..]) {
            continue;
        }
        let file = archive.by_index(*i).map_err(|_| ArchiveError::NotZip)?;
        let cap_total = limits.max_total_bytes - total;
        let cap_ratio = limits
            .max_ratio
            .saturating_mul(file.compressed_size().max(1));
        let cap = cap_total.min(cap_ratio);
        let mut reader = Counted {
            // Stop one byte past the first cap hit.
            inner: file.take(cap.saturating_add(1)),
            cap,
            read: 0,
            broken: false,
        };
        let shown = &path[strip..];
        let visited = visit(shown, &mut reader);
        if visited.is_ok() {
            // Count what `visit` left unread.
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        }
        if reader.broken {
            return Err(ArchiveError::NotZip.into());
        }
        let n = reader.read;
        if n > cap_ratio {
            return Err(ArchiveError::Ratio(path.clone()).into());
        }
        if n > cap_total {
            return Err(ArchiveError::TooLarge.into());
        }
        visited?;
        total += n;
    }
    Ok(())
}

/// Open a zip and check its entry count.
fn open<R: Read + Seek>(source: R, limits: &Limits) -> Result<zip::ZipArchive<R>, ArchiveError> {
    let archive = zip::ZipArchive::new(source).map_err(|_| ArchiveError::NotZip)?;
    if archive.len() > limits.max_entries {
        return Err(ArchiveError::TooManyEntries);
    }
    Ok(archive)
}

/// Pass 1, from the central directory: check every path and keep the
/// files, as `(index, NFC path)`, with how many leading bytes of each path
/// to strip (a shared top folder).
fn scan<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<(Vec<(usize, String)>, usize), ArchiveError> {
    let mut seen = HashSet::new();
    let mut files: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        let file = archive.by_index_raw(i).map_err(|_| ArchiveError::NotZip)?;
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
        files.push((i, path));
    }
    // A file cannot also be a folder on disk: refuse `a` next to `a/b`
    // here, before anything is written.
    for (_, path) in &files {
        let mut folders = path.match_indices('/').map(|(at, _)| &path[..at]);
        if let Some(clash) = folders.find(|folder| seen.contains(*folder)) {
            return Err(ArchiveError::FileFolder(clash.to_string()));
        }
    }
    let strip = top_folder(files.iter().map(|(_, p)| p.as_str()));
    Ok((files, strip))
}

/// The reader `visit_zip` hands out: counts inflated bytes, gives at most
/// one byte past the cap, then fails, so a visitor cannot write past it.
struct Counted<R> {
    inner: std::io::Take<R>,
    cap: u64,
    read: u64,
    /// The inflated data was broken (bad deflate stream, CRC mismatch).
    broken: bool,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.read > self.cap {
            return Err(std::io::Error::other("archive limit reached"));
        }
        let n = self.inner.read(buf).inspect_err(|_| self.broken = true)?;
        self.read += n as u64;
        Ok(n)
    }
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

/// How many leading bytes to strip from every path: the first segment and
/// its `/` when all files share one folder, else none.
fn top_folder<'a>(mut paths: impl Iterator<Item = &'a str>) -> usize {
    let Some(first) = paths.next().and_then(|p| p.split_once('/')).map(|(t, _)| t) else {
        return 0;
    };
    if paths.all(|p| p.split_once('/').is_some_and(|(t, _)| t == first)) {
        first.len() + 1
    } else {
        0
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
        assert_eq!(e.code(), "zip_unsafe_path");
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
    fn files_not_kept_are_not_inflated() {
        let z = build(&[("zeros.bin", &vec![0u8; 1024 * 1024]), ("a.txt", b"a")]);
        let (mut left, mut seen) = (Vec::new(), Vec::new());
        visit_zip_kept(
            std::io::Cursor::new(&z),
            &LIMITS,
            |path: &str| {
                let keep = path != "zeros.bin";
                if !keep {
                    left.push(path.to_string());
                }
                keep
            },
            |path: &str, _: &mut dyn Read| -> Result<(), ArchiveError> {
                seen.push(path.to_string());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(left, ["zeros.bin"]);
        assert_eq!(seen, ["a.txt"]);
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
    /// Each path a visitor saw, with the bytes it read.
    type Seen = Vec<(String, Vec<u8>)>;

    /// What a visitor saw, and how the walk ended.
    fn visit_all(zip: &[u8], limits: &Limits) -> (Seen, Result<(), ArchiveError>) {
        let mut seen = Vec::new();
        let result = visit_zip(std::io::Cursor::new(zip), limits, |path, reader| {
            let mut data = Vec::new();
            let _ = reader.read_to_end(&mut data);
            seen.push((path.to_string(), data));
            Ok::<(), ArchiveError>(())
        });
        (seen, result)
    }

    fn noise(len: u32) -> Vec<u8> {
        (0..len)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect()
    }

    #[test]
    fn visit_streams_each_file_with_the_top_folder_stripped() {
        let z = build(&[
            ("site/index.html", b"<p>x</p>"),
            ("__MACOSX/site/._index.html", b"j"),
            ("site/img/a.png", b"png"),
        ]);
        let (seen, result) = visit_all(&z, &LIMITS);
        result.unwrap();
        assert_eq!(
            seen,
            [
                ("index.html".to_string(), b"<p>x</p>".to_vec()),
                ("img/a.png".to_string(), b"png".to_vec()),
            ]
        );
    }

    #[test]
    fn visit_checks_every_path_before_inflating() {
        let z = build(&[("ok.txt", b"1"), ("../evil", b"x")]);
        let (seen, result) = visit_all(&z, &LIMITS);
        assert!(matches!(result, Err(ArchiveError::UnsafePath(_))));
        assert!(seen.is_empty(), "{seen:?}");
    }

    #[test]
    fn visit_stops_at_the_total_cap_mid_stream() {
        let limits = Limits {
            max_total_bytes: 1000,
            ..LIMITS
        };
        let z = build(&[
            ("a.bin", &noise(600)),
            ("b.bin", &noise(600)),
            ("c.bin", b"c"),
        ]);
        let (seen, result) = visit_all(&z, &limits);
        assert!(matches!(result, Err(ArchiveError::TooLarge)), "{result:?}");
        // The second file is cut one byte past the cap; the third is never read.
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].1.len(), 401);
    }

    #[test]
    fn visit_stops_a_ratio_bomb_mid_stream() {
        let z = build(&[("zeros.txt", &vec![0u8; 1024 * 1024])]);
        let mut read = 0;
        let result = visit_zip(std::io::Cursor::new(&z), &LIMITS, |_, reader| {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => return Ok::<(), ArchiveError>(()),
                    Ok(n) => read += n,
                    Err(_) => return Ok(()),
                }
            }
        });
        assert!(matches!(result, Err(ArchiveError::Ratio(ref p)) if p == "zeros.txt"));
        assert!(read < 1024 * 1024 / 2, "read {read} bytes");
    }

    #[test]
    fn visit_counts_files_the_visitor_does_not_read() {
        let limits = Limits {
            max_total_bytes: 1000,
            ..LIMITS
        };
        let z = build(&[("a.bin", &noise(600)), ("b.bin", &noise(600))]);
        let result = visit_zip(std::io::Cursor::new(&z), &limits, |_, _| {
            Ok::<(), ArchiveError>(())
        });
        assert!(matches!(result, Err(ArchiveError::TooLarge)), "{result:?}");
    }

    #[test]
    fn a_file_that_is_also_a_folder_is_refused() {
        for files in [
            &[("a", &b"1"[..]), ("a/b", &b"2"[..])][..],
            &[("x/a/b/c.txt", &b"2"[..]), ("x/a/b", &b"1"[..])][..],
        ] {
            let z = build(files);
            let (seen, result) = visit_all(&z, &LIMITS);
            assert!(
                matches!(result, Err(ArchiveError::FileFolder(_))),
                "{files:?}: {result:?}"
            );
            assert!(seen.is_empty(), "nothing is visited: {seen:?}");
            let listed = list_zip(std::io::Cursor::new(&z), &LIMITS);
            assert!(
                matches!(listed, Err(ArchiveError::FileFolder(_))),
                "{listed:?}"
            );
        }
        let e = err(&build(&[("a", b"1"), ("a/b", b"2")]), &LIMITS);
        assert_eq!(e.code(), "zip_file_folder");
        assert_eq!(e.path(), Some("a"));
        // A folder entry next to files inside it is no clash.
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        w.add_directory("a/", opts()).unwrap();
        w.start_file("a/b", opts()).unwrap();
        w.write_all(b"x").unwrap();
        w.start_file("ab", opts()).unwrap();
        w.write_all(b"y").unwrap();
        let z = w.finish().unwrap().into_inner();
        assert_eq!(paths(&read_zip(&z, &LIMITS).unwrap()), ["a/b", "ab"]);
    }

    #[test]
    fn list_gives_the_paths_visit_visits() {
        for files in [
            &[
                ("site/index.html", &b"<p>x</p>"[..]),
                ("__MACOSX/site/._index.html", &b"j"[..]),
                ("site/.DS_Store", &b"j"[..]),
                ("site/img/a/b.png", &b"png"[..]),
            ][..],
            &[("a/x.txt", &b"1"[..]), ("b/y.txt", &b"2"[..])][..],
            &[("cafe\u{301}.txt", &b"1"[..])][..],
        ] {
            let z = build(files);
            let (seen, result) = visit_all(&z, &LIMITS);
            result.unwrap();
            let visited: Vec<String> = seen.into_iter().map(|(p, _)| p).collect();
            assert_eq!(
                list_zip(std::io::Cursor::new(&z), &LIMITS).unwrap(),
                visited
            );
        }
    }

    #[test]
    fn list_does_not_inflate() {
        // A ratio bomb is only caught while inflating, so listing passes.
        let z = build(&[("zeros.txt", &vec![0u8; 1024 * 1024])]);
        assert_eq!(
            list_zip(std::io::Cursor::new(&z), &LIMITS).unwrap(),
            ["zeros.txt"]
        );
        assert!(matches!(
            list_zip(std::io::Cursor::new(b"nope"), &LIMITS),
            Err(ArchiveError::NotZip)
        ));
        let z = build(&[("ok.txt", b"1"), ("../evil", b"x")]);
        assert!(matches!(
            list_zip(std::io::Cursor::new(&z), &LIMITS),
            Err(ArchiveError::UnsafePath(_))
        ));
    }

    #[test]
    fn visit_reads_from_a_file() {
        let z = build(&[("t/a.txt", b"one"), ("t/b/c.txt", b"two")]);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&z).unwrap();
        let mut seen = Vec::new();
        visit_zip(file, &LIMITS, |path, reader| {
            let mut data = String::new();
            reader.read_to_string(&mut data).unwrap();
            seen.push((path.to_string(), data));
            Ok::<(), ArchiveError>(())
        })
        .unwrap();
        assert_eq!(
            seen,
            [
                ("a.txt".to_string(), "one".to_string()),
                ("b/c.txt".to_string(), "two".to_string()),
            ]
        );
    }

    #[test]
    fn visit_returns_the_visitor_error_and_stops() {
        #[derive(Debug, PartialEq)]
        enum Mine {
            Archive,
            Stop(String),
        }
        impl From<ArchiveError> for Mine {
            fn from(_: ArchiveError) -> Self {
                Self::Archive
            }
        }
        let z = build(&[("a.txt", b"1"), ("b.txt", b"2"), ("c.txt", b"3")]);
        let mut calls = 0;
        let result = visit_zip(std::io::Cursor::new(&z), &LIMITS, |path, _| {
            calls += 1;
            if path == "b.txt" {
                return Err(Mine::Stop(path.to_string()));
            }
            Ok(())
        });
        assert_eq!(result, Err(Mine::Stop("b.txt".to_string())));
        assert_eq!(calls, 2);
        assert_eq!(
            visit_zip(
                std::io::Cursor::new(b"nope"),
                &LIMITS,
                |_, _| Ok::<(), Mine>(())
            ),
            Err(Mine::Archive)
        );
    }
}
