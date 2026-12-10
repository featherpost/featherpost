//! A theme's files as a zip, byte for byte the same for the same content.
//!
//! Files only (no folder entries), no top-level folder, sorted by path
//! bytes. Every entry is dated 1980-01-01 00:00:00, made by Unix, with
//! mode `0644`;
//! `woff2`, `png`, `jpg` and `webp` are stored (already compressed), every
//! other file deflated at level 6. No extra fields, no archive comment.

use std::io::{Cursor, Write};

use bytes::Bytes;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, System, ZipWriter};

/// Extensions stored without compression.
const STORED: &[&str] = &["woff2", "png", "jpg", "webp"];

/// Zip `files` (paths relative to the theme root, `/`-separated) in the
/// fixed format above. The input order does not matter.
pub fn pack_bytes(files: &[(String, Bytes)]) -> Vec<u8> {
    let mut sorted: Vec<&(String, Bytes)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (path, bytes) in sorted {
        let options = SimpleFileOptions::default()
            .last_modified_time(DateTime::DEFAULT)
            // Unix on every build platform: left unset, a Windows build
            // writes `Dos` and the bytes (and modes) would differ.
            .system(System::Unix)
            .unix_permissions(0o644);
        let options = if stored(path) {
            options.compression_method(CompressionMethod::Stored)
        } else {
            options
                .compression_method(CompressionMethod::Deflated)
                .compression_level(Some(6))
        };
        // Writing to memory cannot fail; a path the zip format cannot hold
        // is a bug in the caller (the walk gives UTF-8 relative paths).
        zip.start_file(path.as_str(), options)
            .expect("zip entry in memory");
        zip.write_all(bytes).expect("zip data in memory");
    }
    zip.finish().expect("zip in memory").into_inner()
}

fn stored(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| STORED.iter().any(|s| ext.eq_ignore_ascii_case(s)))
}
