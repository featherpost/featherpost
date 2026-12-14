//! An upload checked and unpacked into its version folder: the entry page
//! found, files of other types skipped and listed.

use std::path::Path;

use anyhow::Context;
use fp_theme::archive;

use crate::services::{ServiceError, staging};

use super::text::{PageText, page_text};
use super::{ALLOWED_EXTENSIONS, HTML_FILE_MAX, HTML_ZIP_LIMITS, HTML_ZIP_MAX, refused};

/// The name a single uploaded page is stored under.
const SINGLE_ENTRY: &str = "index.html";

/// A checked upload, written to its staging folder.
#[derive(Debug)]
pub struct Bundle {
    /// Path of the entry page among `files`.
    pub entry: String,
    /// Paths of the files stored (allowed extensions only).
    pub files: Vec<String>,
    /// Bytes stored.
    pub size_bytes: u64,
    /// Paths not stored because of their type, sorted.
    pub skipped: Vec<String>,
    /// The first `<title>` of the entry page, decoded and trimmed.
    pub title: Option<String>,
    /// Visible text of the entry page, for search.
    pub text: String,
}

/// The file name of an upload, without any folder a browser may send.
pub(super) fn base_name(upload_name: &str) -> &str {
    upload_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(upload_name)
        .trim()
}

/// The lower-case extension of a path (`""` when it has none).
pub(super) fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn is_html(path: &str) -> bool {
    matches!(extension(path).as_str(), "html" | "htm")
}

/// Check an upload and write the files it keeps to `dir` (created here): a
/// single `.html`/`.htm` file (stored as `index.html`) or a `.zip` bundle
/// (unpacked safely one file at a time, straight to disk; files of other
/// types skipped). The entry page is `entry` when given (it must be one of
/// the stored `.html`/`.htm` files), else `index.html` (or `index.htm`) at
/// the root, else the only `.html`/`.htm` file at the root; it is the only
/// file read back into memory. Every HTML file is at most
/// [`HTML_FILE_MAX`]. Refusals are `ServiceError::Refused` with an admin
/// catalog key (`error.html_*`, `error.zip_*`). On any error `dir` is
/// removed.
pub fn unpack(
    upload_name: &str,
    bytes: &[u8],
    dir: &Path,
    entry: Option<&str>,
) -> Result<Bundle, ServiceError> {
    unpack_from(
        upload_name,
        std::io::Cursor::new(bytes),
        bytes.len() as u64,
        dir,
        entry,
    )
    .inspect_err(|_| staging::remove_dir(dir))
}

/// [`unpack`] reading the upload from the file at `path` (a zip is read
/// through the file, never whole into memory).
pub fn unpack_file(
    upload_name: &str,
    path: &Path,
    dir: &Path,
    entry: Option<&str>,
) -> Result<Bundle, ServiceError> {
    let result = (|| {
        let file =
            std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let len = file
            .metadata()
            .with_context(|| format!("cannot read {}", path.display()))?
            .len();
        unpack_from(upload_name, std::io::BufReader::new(file), len, dir, entry)
    })();
    result.inspect_err(|_| staging::remove_dir(dir))
}

fn unpack_from<R: std::io::Read + std::io::Seek>(
    upload_name: &str,
    mut source: R,
    len: u64,
    dir: &Path,
    entry: Option<&str>,
) -> Result<Bundle, ServiceError> {
    let name = base_name(upload_name);
    let (files, skipped, size_bytes) = match extension(name).as_str() {
        "html" | "htm" => {
            if len > HTML_FILE_MAX as u64 {
                return Err(refused("error.html_file_too_large"));
            }
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(
                &mut std::io::Read::take(&mut source, HTML_FILE_MAX as u64 + 1),
                &mut bytes,
            )
            .context("cannot read the upload")?;
            if bytes.len() > HTML_FILE_MAX {
                return Err(refused("error.html_file_too_large"));
            }
            let size_bytes = staging::write_files(dir, [(SINGLE_ENTRY, &bytes[..])])?;
            (vec![SINGLE_ENTRY.to_string()], Vec::new(), size_bytes)
        }
        "zip" => {
            if len > HTML_ZIP_MAX as u64 {
                return Err(refused("error.html_too_large"));
            }
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
            let (mut files, mut skipped, mut size_bytes) = (Vec::new(), Vec::new(), 0);
            // Skipped types are listed, not inflated: their size or ratio
            // never refuses the bundle.
            let keep = |path: &str| {
                let kept = ALLOWED_EXTENSIONS.contains(&extension(path).as_str());
                if !kept {
                    skipped.push(path.to_string());
                }
                kept
            };
            archive::visit_zip_kept(source, &HTML_ZIP_LIMITS, keep, |path, reader| {
                let html = is_html(path);
                let cap = if html {
                    HTML_FILE_MAX as u64 + 1
                } else {
                    u64::MAX
                };
                let written = write_entry(dir, path, &mut std::io::Read::take(reader, cap))?;
                if html && written > HTML_FILE_MAX as u64 {
                    return Err(ServiceError::Refused {
                        key: "error.html_entry_too_large",
                        detail: Some(path.to_string()),
                    });
                }
                size_bytes += written;
                files.push(path.to_string());
                Ok(())
            })?;
            skipped.sort();
            (files, skipped, size_bytes)
        }
        _ => return Err(refused("error.html_type")),
    };
    let entry = match entry {
        Some(chosen) if is_html(chosen) && files.iter().any(|f| f == chosen) => chosen.to_string(),
        Some(_) => return Err(refused("error.html_no_entry")),
        None => find_entry(&files).ok_or_else(|| refused("error.html_no_entry"))?,
    };
    let page_path = dir.join(&entry);
    let page = std::fs::read(&page_path)
        .with_context(|| format!("cannot read {}", page_path.display()))?;
    let PageText { title, text } = page_text(&page);
    Ok(Bundle {
        entry,
        files,
        size_bytes,
        skipped,
        title,
        text,
    })
}

/// Write one file of a bundle at `path` (checked by `archive`: relative,
/// no `..`) under `dir`. Returns the bytes written.
fn write_entry(dir: &Path, path: &str, reader: &mut impl std::io::Read) -> anyhow::Result<u64> {
    let target = dir.join(path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let mut file = std::fs::File::create(&target)
        .with_context(|| format!("cannot write {}", target.display()))?;
    std::io::copy(reader, &mut file).with_context(|| format!("cannot write {}", target.display()))
}

/// The entry page among the stored files of a bundle.
fn find_entry(files: &[String]) -> Option<String> {
    let root: Vec<&str> = files
        .iter()
        .map(String::as_str)
        .filter(|p| !p.contains('/'))
        .collect();
    for index in ["index.html", "index.htm"] {
        if let Some(found) = root.iter().find(|p| **p == index) {
            return Some(found.to_string());
        }
    }
    for index in ["index.html", "index.htm"] {
        if let Some(found) = root.iter().find(|p| p.eq_ignore_ascii_case(index)) {
            return Some(found.to_string());
        }
    }
    let mut pages = root.iter().filter(|p| is_html(p));
    match (pages.next(), pages.next()) {
        (Some(only), None) => Some(only.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// Unpack into a fresh folder that is dropped with the test.
    fn check_bundle(name: &str, bytes: &[u8]) -> Result<Bundle, ServiceError> {
        let root = tempfile::tempdir().unwrap();
        unpack(name, bytes, &root.path().join("v"), None)
    }

    fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn key(result: Result<Bundle, ServiceError>) -> &'static str {
        match result {
            Err(ServiceError::Refused { key, .. }) => key,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn paths(bundle: &Bundle) -> Vec<&str> {
        let mut p: Vec<&str> = bundle.files.iter().map(String::as_str).collect();
        p.sort();
        p
    }

    #[test]
    fn a_single_page_is_stored_as_index_html() {
        for name in ["Page.HTML", "dir/page.htm", r"C:\x\page.html"] {
            let bundle = check_bundle(name, b"<title>Hi</title><p>body</p>").unwrap();
            assert_eq!(bundle.entry, "index.html", "{name}");
            assert_eq!(paths(&bundle), ["index.html"]);
            assert_eq!(bundle.title.as_deref(), Some("Hi"));
            assert_eq!(bundle.text, "body");
            assert!(bundle.skipped.is_empty());
        }
    }

    #[test]
    fn other_types_are_refused() {
        for name in ["a.pdf", "a", "html", ".html", "a.html.txt", "a.zip.exe"] {
            assert_eq!(key(check_bundle(name, b"x")), "error.html_type", "{name}");
        }
    }

    #[test]
    fn index_html_at_the_root_is_the_entry() {
        let zip = zip_of(&[
            ("index.html", b"<p>i</p>"),
            ("other.html", b"<p>o</p>"),
            ("css/site.css", b"p{}"),
        ]);
        let bundle = check_bundle("b.zip", &zip).unwrap();
        assert_eq!(bundle.entry, "index.html");
        assert_eq!(paths(&bundle), ["css/site.css", "index.html", "other.html"]);
        assert_eq!(bundle.text, "i");

        let zip = zip_of(&[("index.htm", b"x"), ("a.html", b"y")]);
        assert_eq!(check_bundle("b.ZIP", &zip).unwrap().entry, "index.htm");
        let zip = zip_of(&[("Index.HTML", b"x"), ("a.html", b"y")]);
        assert_eq!(check_bundle("b.zip", &zip).unwrap().entry, "Index.HTML");
    }

    #[test]
    fn a_chosen_entry_overrides_the_rule() {
        let zip = zip_of(&[
            ("a.html", b"<title>A</title>"),
            ("b.html", b"<title>B</title>"),
            ("pages/c.htm", b"<title>C</title>"),
            ("x.css", b"p{}"),
        ]);
        let root = tempfile::tempdir().unwrap();
        for (entry, title) in [("b.html", "B"), ("pages/c.htm", "C")] {
            let bundle = unpack("b.zip", &zip, &root.path().join(entry), Some(entry)).unwrap();
            assert_eq!(bundle.entry, entry);
            assert_eq!(bundle.title.as_deref(), Some(title));
        }
        // Only a stored HTML file can be the entry.
        for entry in ["x.css", "nope.html", "../a.html"] {
            let dir = root.path().join("refused");
            assert_eq!(
                key(unpack("b.zip", &zip, &dir, Some(entry))),
                "error.html_no_entry",
                "{entry}"
            );
            assert!(!dir.exists());
        }
        // A single page is stored as index.html.
        let page = b"<title>S</title>".as_slice();
        let dir = root.path().join("single");
        assert_eq!(
            unpack("s.html", page, &dir, Some("index.html"))
                .unwrap()
                .entry,
            "index.html"
        );
        // From a file, the same.
        let file = root.path().join("up.zip");
        std::fs::write(&file, &zip).unwrap();
        let bundle = unpack_file("up.zip", &file, &root.path().join("f"), Some("b.html")).unwrap();
        assert_eq!(bundle.entry, "b.html");
    }

    #[test]
    fn the_only_root_page_is_the_entry() {
        let zip = zip_of(&[("demo.html", b"x"), ("pages/b.html", b"y")]);
        assert_eq!(check_bundle("b.zip", &zip).unwrap().entry, "demo.html");
    }

    #[test]
    fn a_shared_top_folder_is_stripped() {
        let zip = zip_of(&[("site/index.html", b"x"), ("site/img/a.png", b"p")]);
        let bundle = check_bundle("b.zip", &zip).unwrap();
        assert_eq!(bundle.entry, "index.html");
        assert_eq!(paths(&bundle), ["img/a.png", "index.html"]);
    }

    #[test]
    fn no_entry_is_refused() {
        for files in [
            &[("a.html", &b"a"[..]), ("b.html", &b"b"[..])][..],
            &[("pages/a.html", &b"a"[..]), ("css/x.css", &b"b"[..])][..],
            &[("readme.md", &b"a"[..]), ("x.css", &b"b"[..])][..],
        ] {
            assert_eq!(
                key(check_bundle("b.zip", &zip_of(files))),
                "error.html_no_entry"
            );
        }
    }

    #[test]
    fn other_file_types_are_skipped_and_listed() {
        let zip = zip_of(&[
            ("index.html", b"x"),
            ("z/tool.EXE", b"MZ"),
            ("a.php", b"<?php"),
            ("Makefile", b"all:"),
            ("font.WOFF2", b"w"),
            ("app.mjs", b"m"),
        ]);
        let bundle = check_bundle("b.zip", &zip).unwrap();
        assert_eq!(bundle.skipped, ["Makefile", "a.php", "z/tool.EXE"]);
        assert_eq!(paths(&bundle), ["app.mjs", "font.WOFF2", "index.html"]);
    }

    #[test]
    fn archive_errors_keep_their_keys() {
        assert_eq!(
            key(check_bundle("b.zip", b"not a zip")),
            "error.zip_not_zip"
        );
    }

    #[test]
    fn too_large_uploads_are_refused() {
        let page = vec![b' '; HTML_FILE_MAX + 1];
        assert_eq!(
            key(check_bundle("a.html", &page)),
            "error.html_file_too_large"
        );
        assert!(check_bundle("a.html", &page[..HTML_FILE_MAX]).is_ok());
        let zip = vec![0_u8; HTML_ZIP_MAX + 1];
        assert_eq!(key(check_bundle("a.zip", &zip)), "error.html_too_large");
    }

    #[test]
    fn a_zip_is_written_to_the_folder_file_by_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("v");
        let zip = zip_of(&[
            ("site/index.html", b"<title>T</title><p>hello</p>"),
            ("site/css/a.css", b"p{}"),
            ("site/tool.exe", b"MZ"),
        ]);
        let bundle = unpack("b.zip", &zip, &dir, None).unwrap();
        assert_eq!(bundle.entry, "index.html");
        assert_eq!(bundle.size_bytes, 28 + 3);
        assert_eq!(bundle.title.as_deref(), Some("T"));
        assert_eq!(bundle.text, "hello");
        assert_eq!(std::fs::read(dir.join("css/a.css")).unwrap(), b"p{}");
        assert!(!dir.join("tool.exe").exists());
    }

    #[test]
    fn html_files_in_a_zip_over_10_mib_are_refused() {
        let big = vec![b' '; HTML_FILE_MAX + 1];
        for path in ["index.html", "pages/big.HTM"] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("v");
            let zip = if path == "index.html" {
                stored_zip(&[("a.css", b"p{}"), (path, &big)])
            } else {
                stored_zip(&[("a.css", b"p{}"), ("index.html", b"x"), (path, &big)])
            };
            match unpack("b.zip", &zip, &dir, None) {
                Err(ServiceError::Refused { key, detail }) => {
                    assert_eq!(key, "error.html_entry_too_large");
                    assert_eq!(detail.as_deref(), Some(path));
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
            assert!(!dir.exists(), "{path}: the folder is removed");
        }
        // At the limit is fine, and other files may be larger.
        let at_limit = vec![b' '; HTML_FILE_MAX];
        let zip = stored_zip(&[("index.html", &at_limit), ("v.mp3", &big)]);
        assert!(check_bundle("b.zip", &zip).is_ok());
    }

    #[test]
    fn a_skipped_file_is_not_inflated_or_checked() {
        // Zeros compress far past the ratio cap; the file is never stored.
        let zip = zip_of(&[("index.html", b"x"), ("video.mp4", &vec![0u8; 1024 * 1024])]);
        let bundle = check_bundle("b.zip", &zip).unwrap();
        assert_eq!(bundle.skipped, ["video.mp4"]);
        assert_eq!(paths(&bundle), ["index.html"]);
    }

    #[test]
    fn a_refused_zip_leaves_no_folder() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("v");
        // The first file is written before the ratio bomb is found.
        let zip = zip_of(&[("index.html", b"x"), ("zeros.css", &vec![0u8; 1024 * 1024])]);
        assert_eq!(key(unpack("b.zip", &zip, &dir, None)), "error.zip_ratio");
        assert!(!dir.exists());
        assert_eq!(
            key(unpack("b.zip", b"nope", &dir, None)),
            "error.zip_not_zip"
        );
        assert!(!dir.exists());
        let zip = zip_of(&[("a.html", b"a"), ("b.html", b"b")]);
        assert_eq!(
            key(unpack("b.zip", &zip, &dir, None)),
            "error.html_no_entry"
        );
        assert!(!dir.exists());
    }

    #[test]
    fn every_error_key_has_a_message() {
        use crate::render::i18n::{Locale, translate};
        for key in [
            "error.html_type",
            "error.html_no_entry",
            "error.html_too_large",
            "error.html_file_too_large",
            "error.html_entry_too_large",
        ] {
            for locale in [Locale::En, Locale::Vi] {
                assert!(translate(locale, key).is_some(), "{key} {locale:?}");
            }
        }
    }
}
