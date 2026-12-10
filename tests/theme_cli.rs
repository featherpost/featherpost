//! `featherpost theme check`: exit codes 0/1/2 and stdout equal to the
//! library's golden files. It runs before any configuration is read, so
//! `DEPLOY_MODE=split` without hosts does not stop it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fp_theme::folder::walk;
use fp_theme::pack::pack_bytes;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/fp-theme/tests/fixtures")
}

fn golden(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/fp-theme/tests/golden")
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

/// `featherpost theme check <args>` in `dir`, with no environment but
/// `DEPLOY_MODE=split` (and no hosts, which the server would refuse).
fn check(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_featherpost"))
        .args(["theme", "check"])
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("DEPLOY_MODE", "split")
        .output()
        .unwrap()
}

/// Same normalisation as the library's golden test: the zip size.
fn normalise_text(text: &str) -> String {
    const MARK: &str = "zip       ";
    text.lines()
        .map(|line| match line.find(MARK) {
            Some(at) => {
                let (head, rest) = line.split_at(at + MARK.len());
                let size = rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
                format!("{head}<n>{size}\n")
            }
            None => format!("{line}\n"),
        })
        .collect()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn a_passing_theme_exits_0_with_the_golden_report() {
    let out = check(&fixtures(), &["minimal"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(normalise_text(&stdout(&out)), golden("ok.txt"));
    assert!(out.stderr.is_empty());
}

#[test]
fn json_equals_the_golden_file() {
    let out = check(&fixtures(), &["minimal", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.ends_with("}\n"));
    let mut json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(json["stats"]["zip_bytes"].as_u64().unwrap() > 0);
    json["stats"]["zip_bytes"] = 0.into();
    let expected: serde_json::Value = serde_json::from_str(&golden("ok.json")).unwrap();
    assert_eq!(json, expected);
}

#[test]
fn strict_fails_on_a_warning() {
    let out = check(&fixtures(), &["minimal", "--strict"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("warning: assets/screenshot.png"));
}

#[test]
fn a_broken_theme_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let theme = dir.path().join("broken");
    copy_dir(&fixtures().join("minimal"), &theme);
    std::fs::remove_file(theme.join("templates/404.html")).unwrap();
    let out = check(dir.path(), &["broken"]);
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    assert!(text.contains("error: templates/404.html: missing; every theme needs it\n"));
    assert!(text.ends_with("FAILED: the admin would refuse this theme\n"));
}

#[test]
fn a_missing_path_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let out = check(dir.path(), &["nope"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(stderr.contains("nope"), "{stderr}");
}

#[test]
fn not_a_zip_or_folder_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("theme.tar"), "x").unwrap();
    let out = check(dir.path(), &["theme.tar"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}

#[test]
fn a_packed_zip_passes() {
    let dir = tempfile::tempdir().unwrap();
    let zip = pack_bytes(&walk(&fixtures().join("minimal")).unwrap().files);
    std::fs::write(dir.path().join("x.zip"), zip).unwrap();
    let out = check(dir.path(), &["x.zip"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).starts_with("Checking x.zip (zip)\n"));
}

#[test]
fn a_closed_pipe_is_not_a_panic() {
    use std::io::Read;
    use std::process::Stdio;

    // Like `featherpost theme check minimal | head -c 1`: the reader takes
    // one byte and goes away.
    let mut child = Command::new(env!("CARGO_BIN_EXE_featherpost"))
        .args(["theme", "check", "minimal"])
        .current_dir(fixtures())
        .env_clear()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut first = [0u8; 1];
    stdout.read_exact(&mut first).unwrap();
    drop(stdout);
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
}
