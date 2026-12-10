//! Checks the layer rules of docs/conventions.md §2.2 on `src/`:
//! which `crate::` modules each layer may import, and that HTTP types and
//! SQL stay in their own layers. Test modules (`#[cfg(test)]` and below)
//! are not checked.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Layer directory (or root module file) → the top-level `crate::` modules
/// it may use.
const ALLOWED: &[(&str, &[&str])] = &[
    (
        "web",
        &[
            "web",
            "services",
            "render",
            "security",
            "app",
            "config",
            "error",
            "page_cache",
        ],
    ),
    (
        "services",
        &["services", "repo", "render", "security", "db", "config"],
    ),
    ("repo", &["repo", "db"]),
    ("render", &["render"]),
    ("security", &["security"]),
    // Root modules: no `web`, no `repo`.
    ("jobs", &["jobs", "services", "db", "page_cache"]),
    ("page_cache", &["page_cache"]),
];

/// Only these may name axum, tower or HTTP types.
const HTTP_ALLOWED: &[&str] = &["web/", "app.rs", "error.rs", "main.rs", "healthcheck.rs"];
/// Only these may run SQL.
const SQL_ALLOWED: &[&str] = &["repo/", "db.rs"];

fn src_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            src_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The file without its test module.
fn production_code(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap();
    match text.find("#[cfg(test)]") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}

/// Top-level module names after every `crate::`, including `crate::{a, b::c}`.
fn crate_modules(code: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (i, _) in code.match_indices("crate::") {
        let rest = &code[i + "crate::".len()..];
        if let Some(group) = rest.strip_prefix('{') {
            let mut depth = 0;
            let mut item = String::new();
            let mut at_start = true;
            for c in group.chars() {
                match c {
                    '{' => depth += 1,
                    '}' if depth == 0 => break,
                    '}' => depth -= 1,
                    ',' if depth == 0 => at_start = true,
                    _ => {}
                }
                if at_start && depth == 0 {
                    if c.is_alphanumeric() || c == '_' {
                        item.push(c);
                    } else if !item.is_empty() {
                        found.insert(std::mem::take(&mut item));
                        at_start = false;
                    }
                }
            }
        } else {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                found.insert(name);
            }
        }
    }
    found
}

fn relative(path: &Path) -> String {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    path.strip_prefix(src)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

fn all_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    src_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    files.sort();
    files
}

#[test]
fn layers_import_only_what_they_may() {
    let mut errors = Vec::new();
    for path in all_files() {
        let rel = relative(&path);
        let Some((_, allowed)) = ALLOWED.iter().find(|(layer, _)| {
            rel.starts_with(&format!("{layer}/")) || rel == format!("{layer}.rs")
        }) else {
            continue;
        };
        for module in crate_modules(&production_code(&path)) {
            if !allowed.contains(&module.as_str()) {
                errors.push(format!("{rel} uses crate::{module}"));
            }
        }
    }
    assert!(
        errors.is_empty(),
        "layer rule broken (docs/conventions.md §2.2):\n{}",
        errors.join("\n")
    );
}

#[test]
fn http_stays_in_web() {
    let mut errors = Vec::new();
    for path in all_files() {
        let rel = relative(&path);
        if HTTP_ALLOWED.iter().any(|p| rel.starts_with(p)) {
            continue;
        }
        let code = production_code(&path);
        for word in ["axum::", "tower::", "tower_http::", "http::"] {
            if code.contains(word) {
                errors.push(format!("{rel} uses {word}"));
            }
        }
    }
    assert!(
        errors.is_empty(),
        "only web/ knows about HTTP:\n{}",
        errors.join("\n")
    );
}

#[test]
fn sql_stays_in_repo() {
    let mut errors = Vec::new();
    for path in all_files() {
        let rel = relative(&path);
        if SQL_ALLOWED.iter().any(|p| rel.starts_with(p)) {
            continue;
        }
        let code = production_code(&path);
        for word in ["sqlx::query", "query_as(", "query_scalar("] {
            if code.contains(word) {
                errors.push(format!("{rel} uses {word}"));
            }
        }
    }
    assert!(
        errors.is_empty(),
        "only repo/ contains SQL:\n{}",
        errors.join("\n")
    );
}

/// The theme library is below `render`: storage, security and the jobs
/// never name it (docs/conventions.md §2.2).
#[test]
fn theme_lib_stays_out_of_storage() {
    let mut errors = Vec::new();
    for path in all_files() {
        let rel = relative(&path);
        let storage = ["repo/", "security/", "jobs/"]
            .iter()
            .any(|p| rel.starts_with(p))
            || ["db.rs", "page_cache.rs"]
                .iter()
                .any(|f| rel == *f || rel.ends_with(&format!("/{f}")));
        if storage && production_code(&path).contains("fp_theme") {
            errors.push(rel);
        }
    }
    assert!(
        errors.is_empty(),
        "fp_theme named outside render, services and web:\n{}",
        errors.join("\n")
    );
}

#[test]
fn parser_reads_grouped_imports() {
    let found = crate_modules(
        "use crate::{repo::{self, users::User}, security::tokens};\nlet x = crate::db::open;",
    );
    let names: Vec<_> = found.into_iter().collect();
    assert_eq!(names, ["db", "repo", "security"]);
}

/// The server never depends on the theme kit: the kit is an author's tool
/// and must stay out of the server build and the image.
#[test]
fn server_does_not_depend_on_the_kit() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let manifest: toml::Table = std::fs::read_to_string(path).unwrap().parse().unwrap();
    for section in ["dependencies", "dev-dependencies"] {
        let table = manifest
            .get(section)
            .and_then(|value| value.as_table())
            .unwrap_or_else(|| panic!("[{section}] missing in Cargo.toml"));
        assert!(
            !table.contains_key("fp-theme-kit"),
            "[{section}] names fp-theme-kit"
        );
        assert!(table.contains_key("fp-theme") || section == "dev-dependencies");
    }
}
