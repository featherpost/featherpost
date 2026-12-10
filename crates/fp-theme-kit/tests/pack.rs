//! `fp_theme_kit::pack::pack`: the zip it writes is the library's
//! `pack_bytes` of the folder, it is written atomically, an existing file
//! is kept unless `force`, and a refused theme writes nothing.

use std::fs;
use std::path::{Path, PathBuf};

use fp_theme::check::check_zip;
use fp_theme::folder::walk;
use fp_theme::pack::pack_bytes;
use fp_theme_kit::pack::{PackError, pack};

fn minimal() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fp-theme/tests/fixtures/minimal")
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

/// Every file below `dir`, by relative path, with its bytes.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn visit(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                visit(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                out.push((rel, fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    visit(dir, dir, &mut out);
    out.sort();
    out
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn writes_the_library_zip_under_its_name_and_version() {
    let out = tempfile::tempdir().unwrap();
    let before = snapshot(&minimal());

    let packed = pack(&minimal(), Some(out.path()), false).unwrap();

    assert_eq!(packed.path, out.path().join("minimal-1.0.0.zip"));
    let bytes = fs::read(&packed.path).unwrap();
    let expected = pack_bytes(&walk(&minimal()).unwrap().files);
    assert_eq!(bytes, expected);
    assert_eq!(packed.bytes, bytes.len() as u64);
    assert_eq!(packed.sha256, check_zip(&bytes).unwrap().sha256);
    assert_eq!(names(out.path()), ["minimal-1.0.0.zip"]);
    assert_eq!(snapshot(&minimal()), before, "the source folder changed");
}

#[test]
fn an_existing_file_is_kept_unless_forced() {
    let out = tempfile::tempdir().unwrap();
    pack(&minimal(), Some(out.path()), false).unwrap();
    let target = out.path().join("minimal-1.0.0.zip");
    fs::write(&target, b"old").unwrap();

    match pack(&minimal(), Some(out.path()), false) {
        Err(err @ PackError::Exists(_)) => {
            assert_eq!(err.exit_code(), 2);
            let PackError::Exists(path) = err else {
                unreachable!()
            };
            assert_eq!(path, target);
        }
        other => panic!("expected Exists, got {other:?}"),
    }
    assert_eq!(fs::read(&target).unwrap(), b"old");
    assert_eq!(
        names(out.path()),
        ["minimal-1.0.0.zip"],
        "a temp file was left"
    );

    let packed = pack(&minimal(), Some(out.path()), true).unwrap();
    assert_eq!(packed.path, target);
    assert_eq!(
        fs::read(&target).unwrap(),
        pack_bytes(&walk(&minimal()).unwrap().files)
    );
    assert_eq!(names(out.path()), ["minimal-1.0.0.zip"]);
}

#[test]
fn out_ending_in_zip_names_the_file() {
    let out = tempfile::tempdir().unwrap();
    let target = out.path().join("x.zip");
    let packed = pack(&minimal(), Some(&target), false).unwrap();
    assert_eq!(packed.path, target);
    assert!(target.is_file());
    assert_eq!(names(out.path()), ["x.zip"]);
}

#[test]
fn a_refused_theme_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let theme = dir.path().join("broken");
    copy_dir(&minimal(), &theme);
    fs::remove_file(theme.join("templates/404.html")).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();

    match pack(&theme, Some(&out), false) {
        Err(err @ PackError::Refused(_)) => {
            assert_eq!(err.exit_code(), 1);
            let PackError::Refused(report) = err else {
                unreachable!()
            };
            assert!(!report.ok());
            assert!(report.to_text().contains("templates/404.html"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(names(&out).is_empty(), "{:?}", names(&out));
}

#[test]
fn a_missing_folder_is_an_input_error() {
    let dir = tempfile::tempdir().unwrap();
    let err = pack(&dir.path().join("nope"), Some(dir.path()), false).unwrap_err();
    assert!(matches!(err, PackError::Input(_)), "{err:?}");
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().contains("nope"), "{err}");
}

#[test]
fn a_zip_is_not_a_folder_to_pack() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("t.zip");
    fs::write(&zip, pack_bytes(&walk(&minimal()).unwrap().files)).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    let err = pack(&zip, Some(&out), false).unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert!(names(&out).is_empty());
}

#[test]
fn a_missing_out_folder_is_an_io_error_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let err = pack(&minimal(), Some(&dir.path().join("missing/")), false).unwrap_err();
    assert!(matches!(err, PackError::Io(_)), "{err:?}");
    assert_eq!(err.exit_code(), 2);
    assert!(names(dir.path()).is_empty());
}
