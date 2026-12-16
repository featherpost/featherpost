//! The routes the admin and API routers register, read from their sources.

use std::collections::BTreeSet;
use std::path::Path;

/// Files that only put other routers together (`merge`, `nest`): they
/// build a router but register no route themselves.
const COMPOSE_ONLY: [&str; 2] = ["web/api/mod.rs", "web/api/v1/mod.rs"];

/// Every `(METHOD, path)` the admin and API routers register, read from
/// their sources (test modules left out). `ANY` for `any(...)`.
pub fn registered_routes() -> BTreeSet<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let all: Vec<String> = files
        .iter()
        .map(|f| std::fs::read_to_string(f).unwrap())
        .collect();
    let mut routes = BTreeSet::new();
    for (dir, prefix) in [("web/admin", ""), ("web/api", "/api/v1")] {
        let mut mine = Vec::new();
        rust_files(&src.join(dir), &mut mine);
        for file in mine {
            let text = std::fs::read_to_string(&file).unwrap();
            let text = without_tests_and_comments(&text);
            let calls = route_calls(&text);
            let name = file
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            // A route the reader cannot see would have no row and no check.
            assert!(
                !text.contains(".route_service("),
                "{name}: `.route_service(` is not read by this test"
            );
            if COMPOSE_ONLY.contains(&name.as_str()) {
                assert!(
                    calls.is_empty(),
                    "{name} registers routes now: add it back to the scan"
                );
            } else if text.contains("Router::new") {
                assert!(
                    !calls.is_empty(),
                    "{name} builds a router but no route was read"
                );
            }
            for (path, methods) in calls {
                let path = resolve(&path, &all);
                // `api/mod.rs` only nests `v1`; its paths are relative.
                let full = if prefix.is_empty() || path.starts_with("/api/") {
                    path
                } else {
                    format!("{prefix}{path}")
                };
                assert!(!methods.is_empty(), "no method found for {full}");
                for m in methods {
                    routes.insert((m, full.clone()));
                }
            }
        }
    }
    routes
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The source before its `#[cfg(test)] mod` (a lone `#[cfg(test)]` on an
/// item is kept), without comment lines.
fn without_tests_and_comments(text: &str) -> String {
    let text = text.split("#[cfg(test)]\nmod ").next().unwrap();
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The arguments of every `.route(` call: the path expression and the
/// methods of the method router (`get(..).post(..)`).
fn route_calls(text: &str) -> Vec<(String, Vec<String>)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(".route(") {
        let start = from + at + ".route(".len();
        let args = top_level_args(bytes, start);
        from = start;
        let [path, method_router] = args.as_slice() else {
            panic!("unexpected .route( call near {}", &text[start..start + 60]);
        };
        out.push((path.trim().to_string(), methods(method_router)));
    }
    out
}

/// The comma-separated arguments of the call whose `(` ends before `start`.
fn top_level_args(bytes: &[u8], start: usize) -> Vec<String> {
    let mut depth = 0i32;
    let mut args = Vec::new();
    let mut current = String::new();
    let mut i = start;
    while i < bytes.len() {
        let c = bytes[i] as char;
        match c {
            '"' => {
                let end = string_end(bytes, i);
                current.push_str(std::str::from_utf8(&bytes[i..=end]).unwrap());
                i = end + 1;
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                if !current.trim().is_empty() {
                    args.push(current);
                }
                return args;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                args.push(std::mem::take(&mut current));
                i += 1;
                continue;
            }
            _ => {}
        }
        current.push(c);
        i += 1;
    }
    panic!("unterminated call");
}

/// The index of the `"` closing the string literal opened at `open`.
fn string_end(bytes: &[u8], open: usize) -> usize {
    let mut i = open + 1;
    while bytes[i] != b'"' {
        if bytes[i] == b'\\' {
            i += 1;
        }
        i += 1;
    }
    i
}

/// The HTTP methods named at the top level of a method router expression.
fn methods(expr: &str) -> Vec<String> {
    const NAMES: [&str; 8] = [
        "get", "post", "put", "patch", "delete", "head", "options", "any",
    ];
    let bytes = expr.as_bytes();
    let mut depth = 0;
    let mut ident = String::new();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '"' {
            i = string_end(bytes, i) + 1;
            ident.clear();
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            ident.push(c);
        } else {
            if c == '(' {
                if depth == 0 && NAMES.contains(&ident.as_str()) {
                    found.push(ident.to_uppercase());
                }
                depth += 1;
            } else if c == ')' {
                depth -= 1;
            } else if c == '{' || c == '[' {
                depth += 1;
            } else if c == '}' || c == ']' {
                depth -= 1;
            }
            ident.clear();
        }
        i += 1;
    }
    found
}

/// A path literal's value, or the value of the `&str` constant it names.
fn resolve(expr: &str, sources: &[String]) -> String {
    if let Some(lit) = expr.strip_prefix('"') {
        return lit.strip_suffix('"').unwrap().to_string();
    }
    let name = expr.rsplit("::").next().unwrap();
    let marker = format!("const {name}: &str = \"");
    for text in sources {
        if let Some(at) = text.find(&marker) {
            let rest = &text[at + marker.len()..];
            return rest[..rest.find('"').unwrap()].to_string();
        }
    }
    panic!("cannot resolve the route path {expr}");
}
