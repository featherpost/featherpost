//! Pinned inputs of the build. The Rust toolchain is written in four places;
//! they must agree, or CI, the image and local builds use different
//! compilers. The embedded fonts must match their recorded sums.

use std::path::Path;

fn read(path: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
        .unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The text between `start` and the next `end` after it, on the first line
/// holding `start`.
fn between<'a>(text: &'a str, start: &str, end: char) -> &'a str {
    let line = text
        .lines()
        .find(|l| l.contains(start))
        .unwrap_or_else(|| panic!("no line with {start:?}"));
    let rest = &line[line.find(start).unwrap() + start.len()..];
    &rest[..rest.find(end).unwrap_or(rest.len())]
}

#[test]
fn toolchain_versions_agree() {
    let pinned = between(&read("rust-toolchain.toml"), "channel = \"", '"').to_string();
    assert!(!pinned.is_empty());
    let (dockerfile, ci_file, manifest) = (
        read("Dockerfile"),
        read(".github/workflows/ci.yml"),
        read("Cargo.toml"),
    );
    let docker = between(&dockerfile, "FROM rust:", '-');
    let ci = between(&ci_file, "toolchain: \"", '"');
    let cargo = between(&manifest, "rust-version = \"", '"');
    assert_eq!(docker, pinned, "Dockerfile `FROM rust:`");
    assert_eq!(ci, pinned, ".github/workflows/ci.yml `toolchain:`");
    assert_eq!(cargo, pinned, "Cargo.toml `rust-version`");
}

/// The embedded fonts are the ones `scripts/fetch-fonts.sh` verified:
/// every file under `assets/fonts/` is in its `SHA256SUMS` with that hash.
#[test]
fn font_files_match_their_sums() {
    use sha2::{Digest, Sha256};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let sums = read("assets/fonts/SHA256SUMS");
    let mut listed = std::collections::BTreeSet::new();
    for line in sums.lines() {
        let (hash, name) = line.split_once("  ").expect("`<sha256>  <path>` lines");
        let bytes = std::fs::read(root.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let got: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(got, hash, "{name}");
        listed.insert(name.to_string());
    }
    for family in std::fs::read_dir(&root).unwrap() {
        let family = family.unwrap().path();
        if !family.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(&family).unwrap() {
            let file = file.unwrap().path();
            let name = file
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            assert!(listed.contains(&name), "{name} is not in SHA256SUMS");
        }
    }
}
