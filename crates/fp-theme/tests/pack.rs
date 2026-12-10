//! `pack_bytes`: the same content always gives the same zip, in the
//! documented format, and the packed minimal theme passes the check.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use fp_theme::check::check_zip;
use fp_theme::folder::walk;
use fp_theme::pack::pack_bytes;

fn minimal() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal")
}

fn files_of(dir: &Path) -> Vec<(String, Vec<u8>)> {
    walk(dir)
        .unwrap()
        .files
        .into_iter()
        .map(|(p, b)| (p, b.to_vec()))
        .collect()
}

fn write_all(root: &Path, files: &[(String, Vec<u8>)]) {
    for (path, bytes) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

#[test]
fn the_same_content_gives_the_same_bytes() {
    let first = pack_bytes(&walk(&minimal()).unwrap().files);
    let second = pack_bytes(&walk(&minimal()).unwrap().files);
    assert_eq!(first, second);

    // Rewritten files (new modification times) pack the same.
    let files = files_of(&minimal());
    let dir = tempfile::tempdir().unwrap();
    write_all(dir.path(), &files);
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_all(dir.path(), &files);
    assert_eq!(pack_bytes(&walk(dir.path()).unwrap().files), first);

    // Files created in reverse order pack the same.
    let reversed = tempfile::tempdir().unwrap();
    let mut backwards = files.clone();
    backwards.reverse();
    write_all(reversed.path(), &backwards);
    assert_eq!(pack_bytes(&walk(reversed.path()).unwrap().files), first);

    // The input order does not matter either.
    let mut shuffled: Vec<(String, Bytes)> = walk(&minimal()).unwrap().files;
    shuffled.reverse();
    assert_eq!(pack_bytes(&shuffled), first);
}

#[test]
fn the_zip_format_is_fixed() {
    let files = vec![
        (
            "templates/x.html".to_string(),
            Bytes::from_static(b"<p>x</p>"),
        ),
        ("assets/a.png".to_string(), Bytes::from_static(b"png data")),
        ("assets/f.woff2".to_string(), Bytes::from_static(b"woff2")),
        ("assets/s.css".to_string(), Bytes::from_static(b"body{}")),
        ("theme.toml".to_string(), Bytes::from_static(b"name = 1")),
    ];
    let zip = pack_bytes(&files);
    let mut archive = zip::ZipArchive::new(Cursor::new(&zip)).unwrap();
    assert!(archive.comment().is_empty());
    let mut names = Vec::new();
    for i in 0..archive.len() {
        let file = archive.by_index(i).unwrap();
        names.push(file.name().unwrap().to_string());
        assert!(!file.is_dir());
        let time = file.last_modified().unwrap();
        assert_eq!(
            (
                time.year(),
                time.month(),
                time.day(),
                time.hour(),
                time.minute(),
                time.second()
            ),
            (1980, 1, 1, 0, 0, 0),
            "{}",
            file.name().unwrap()
        );
        assert_eq!(file.unix_mode().map(|m| m & 0o777), Some(0o644));
        assert!(file.extra_data().is_none_or(|e| e.is_empty()));
        let stored =
            file.name().unwrap().ends_with(".png") || file.name().unwrap().ends_with(".woff2");
        let expected = if stored {
            zip::CompressionMethod::Stored
        } else {
            zip::CompressionMethod::Deflated
        };
        assert_eq!(file.compression(), expected, "{}", file.name().unwrap());
    }
    assert_eq!(
        names,
        [
            "assets/a.png",
            "assets/f.woff2",
            "assets/s.css",
            "templates/x.html",
            "theme.toml"
        ]
    );
}

#[test]
fn the_packed_minimal_theme_passes_the_check() {
    let zip = pack_bytes(&walk(&minimal()).unwrap().files);
    let checked = check_zip(&zip).unwrap();
    assert_eq!(checked.theme.name(), "minimal");
    assert_eq!(checked.files.len(), 13);
}

#[test]
fn every_entry_is_made_by_unix_with_mode_0644() {
    let zip = pack_bytes(&walk(&minimal()).unwrap().files);
    let mut archive = zip::ZipArchive::new(Cursor::new(&zip)).unwrap();
    assert_eq!(archive.len(), 13);
    for i in 0..archive.len() {
        let file = archive.by_index(i).unwrap();
        let name = file.name().unwrap().to_string();
        assert_eq!(file.system(), zip::System::Unix, "{name}");
        assert_eq!(file.unix_mode(), Some(0o100644), "{name}");
    }
}
