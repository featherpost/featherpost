//! Walking a theme folder: the skip list, links, NFC names and the limits,
//! which stop the walk before anything is zipped.

use std::fs;
use std::path::{Path, PathBuf};

use fp_theme::archive::ArchiveError;
use fp_theme::check::{THEME_ZIP_LIMITS, ZipCheckError, check_zip};
use fp_theme::folder::{FolderError, fingerprint, walk};
use fp_theme::pack::pack_bytes;

fn minimal() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal")
}

/// A copy of the minimal theme in a temporary folder.
fn copy_minimal() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&minimal(), dir.path());
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn write(root: &Path, path: &str, content: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn paths(files: &[(String, bytes::Bytes)]) -> Vec<&str> {
    files.iter().map(|(p, _)| p.as_str()).collect()
}

fn refused(result: Result<fp_theme::folder::Walked, FolderError>) -> ArchiveError {
    match result {
        Err(FolderError::Refused(err)) => err,
        Err(other) => panic!("expected a refusal, got {other:?}"),
        Ok(walked) => panic!("expected a refusal, got {:?}", paths(&walked.files)),
    }
}

#[test]
fn the_minimal_theme_walks_sorted() {
    let walked = walk(&minimal()).unwrap();
    assert_eq!(
        paths(&walked.files),
        [
            "LICENSE",
            "README.md",
            "assets/style.css",
            "locales/en.toml",
            "locales/vi.toml",
            "templates/404.html",
            "templates/base.html",
            "templates/index.html",
            "templates/post.html",
            "templates/search.html",
            "templates/tag.html",
            "templates/tags.html",
            "theme.toml",
        ]
    );
    assert!(walked.skipped.is_empty());
}

#[test]
fn the_skip_list_is_skipped_and_listed() {
    let dir = copy_minimal();
    let root = dir.path();
    write(root, ".git/HEAD", b"ref: refs/heads/main\n");
    write(root, ".git/objects/ab/cdef", b"x");
    write(root, ".git/config", b"[core]\n");
    write(root, ".DS_Store", b"\0\0");
    write(root, "__MACOSX/._theme.toml", b"x");
    write(root, "templates/a~", b"backup");
    write(root, "node_modules/x/index.css", b"x");
    write(root, "old.ZIP", b"PK");
    write(root, "Thumbs.db", b"x");
    write(root, "assets/desktop.ini", b"x");
    write(root, "assets/.hidden.css", b"x");
    // A nested zip is not skipped: it is packed, and the check refuses it.
    write(root, "assets/x.zip", b"PK");

    let walked = walk(root).unwrap();
    assert_eq!(
        walked.skipped,
        [
            ".DS_Store",
            ".git/ (3 files)",
            "Thumbs.db",
            "__MACOSX/ (1 file)",
            "assets/.hidden.css",
            "assets/desktop.ini",
            "node_modules/ (1 file)",
            "old.ZIP",
            "templates/a~",
        ]
    );
    let packed = paths(&walked.files);
    assert!(packed.contains(&"assets/x.zip"), "{packed:?}");
    assert_eq!(packed.len(), 14);

    let err = check_zip(&pack_bytes(&walked.files)).unwrap_err();
    let ZipCheckError::Theme(err) = err else {
        panic!("expected a theme refusal, got {err:?}");
    };
    assert_eq!(err.path.as_deref(), Some("assets/x.zip"));
}

#[cfg(unix)]
#[test]
fn a_symlink_is_refused_with_its_path() {
    let dir = copy_minimal();
    std::os::unix::fs::symlink("style.css", dir.path().join("assets/link.css")).unwrap();
    let err = refused(walk(dir.path()));
    assert_eq!(err.code(), "zip_link");
    assert_eq!(err.path(), Some("assets/link.css"));
    assert!(matches!(
        fingerprint(dir.path()),
        Err(FolderError::Refused(ArchiveError::Link(_)))
    ));
}

#[test]
fn names_are_nfc() {
    let dir = copy_minimal();
    // "é" as `e` + combining acute (NFD), as macOS file systems may store it.
    write(dir.path(), "assets/cafe\u{301}.txt", b"x");
    let walked = walk(dir.path()).unwrap();
    assert!(
        paths(&walked.files).contains(&"assets/caf\u{e9}.txt"),
        "{:?}",
        paths(&walked.files)
    );
}

#[test]
fn file_501_stops_the_walk() {
    let dir = copy_minimal();
    // 13 files already; 488 more make 501.
    for i in 0..488 {
        write(dir.path(), &format!("assets/f{i:03}.txt"), b"x");
    }
    let err = refused(walk(dir.path()));
    assert_eq!(err.code(), "zip_too_many");

    // 500 files are fine.
    fs::remove_file(dir.path().join("assets/f000.txt")).unwrap();
    assert_eq!(walk(dir.path()).unwrap().files.len(), 500);
}

#[test]
fn more_than_50_mib_stops_the_walk() {
    let dir = copy_minimal();
    let big = fs::File::create(dir.path().join("assets/big.txt")).unwrap();
    // Sparse: takes no space on disk, and the walk must not read it.
    big.set_len(51 * 1024 * 1024).unwrap();
    let err = refused(walk(dir.path()));
    assert_eq!(err.code(), "zip_too_large");
}

#[test]
fn a_missing_folder_is_an_io_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        walk(&dir.path().join("nope")),
        Err(FolderError::Io(_))
    ));
}

#[test]
fn fingerprint_lists_the_walked_files() {
    let dir = copy_minimal();
    write(dir.path(), ".git/HEAD", b"x");
    let print = fingerprint(dir.path()).unwrap();
    let walked = walk(dir.path()).unwrap();
    let names: Vec<&str> = print.iter().map(|(p, _, _)| p.as_str()).collect();
    assert_eq!(names, paths(&walked.files));
    let sizes: Vec<u64> = print.iter().map(|(_, n, _)| *n).collect();
    let lens: Vec<u64> = walked.files.iter().map(|(_, b)| b.len() as u64).collect();
    assert_eq!(sizes, lens);
}

#[test]
fn fingerprint_ignores_what_is_inside_a_skipped_folder() {
    let dir = copy_minimal();
    for i in 0..5_000 {
        write(
            dir.path(),
            &format!("node_modules/pkg{}/f{i}.js", i % 50),
            b"",
        );
    }
    write(dir.path(), ".git/objects/ab/cd", b"x");
    let before = fingerprint(dir.path()).unwrap();
    assert_eq!(before.len(), walk(dir.path()).unwrap().files.len());
    write(dir.path(), "node_modules/pkg1/f1.js", b"changed");
    write(dir.path(), "node_modules/pkg1/new.js", b"new");
    assert_eq!(fingerprint(dir.path()).unwrap(), before);
}

#[test]
fn fingerprint_stops_past_the_entry_limit() {
    let dir = copy_minimal();
    let have = walk(dir.path()).unwrap().files.len();
    for i in 0..(THEME_ZIP_LIMITS.max_entries - have) {
        write(dir.path(), &format!("assets/f{i}.txt"), b"");
    }
    assert_eq!(
        fingerprint(dir.path()).unwrap().len(),
        THEME_ZIP_LIMITS.max_entries
    );
    write(dir.path(), "assets/one-more.txt", b"");
    assert!(matches!(
        fingerprint(dir.path()),
        Err(FolderError::Refused(ArchiveError::TooManyEntries))
    ));
    assert_eq!(refused(walk(dir.path())).code(), "zip_too_many");
}
