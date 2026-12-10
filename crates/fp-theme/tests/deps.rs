//! The library has no HTTP, database or async runtime: its manifest may
//! name only these dependencies, so axum, tower, sqlx, tokio, ammonia,
//! clap or anyhow cannot creep in.

use std::collections::BTreeSet;

const ALLOWED: &[&str] = &[
    "bytes",
    "jiff",
    "minijinja",
    "serde",
    "serde_json",
    "sha2",
    "thiserror",
    "toml",
    "tracing",
    "unicode-normalization",
    "zip",
];

const DEV_ALLOWED: &[&str] = &["tempfile"];

fn keys(manifest: &toml::Table, section: &str) -> BTreeSet<String> {
    manifest
        .get(section)
        .and_then(|s| s.as_table())
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default()
}

fn manifest() -> toml::Table {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    text.parse().unwrap()
}

#[test]
fn dependencies_stay_on_the_allowlist() {
    let manifest = manifest();
    let deps = keys(&manifest, "dependencies");
    assert!(!deps.is_empty());
    let extra: Vec<_> = deps
        .iter()
        .filter(|d| !ALLOWED.contains(&d.as_str()))
        .collect();
    assert!(extra.is_empty(), "not allowed in the library: {extra:?}");

    let dev = keys(&manifest, "dev-dependencies");
    let extra: Vec<_> = dev
        .iter()
        .filter(|d| !DEV_ALLOWED.contains(&d.as_str()))
        .collect();
    assert!(
        extra.is_empty(),
        "not allowed as a dev-dependency: {extra:?}"
    );

    for section in ["build-dependencies", "target"] {
        assert!(manifest.get(section).is_none(), "no [{section}] section");
    }
}
