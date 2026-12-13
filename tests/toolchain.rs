//! The Rust toolchain is written in four places; they must agree, or CI,
//! the image and local builds use different compilers.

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
