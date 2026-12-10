//! `fpost-theme check` and `fpost-theme pack`: exit codes 0/1/2, and `check` prints the
//! same bytes as `fpost theme check` (the library's golden files).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fp_theme::CONTRACT_VERSION;
use fp_theme::folder::walk;
use fp_theme::pack::pack_bytes;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fp-theme/tests/fixtures")
}

fn golden(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fp-theme/tests/golden")
        .join(name);
    fs::read_to_string(path).unwrap()
}

/// `fpost-theme <args>` in `dir`, with no environment.
fn kit(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fpost-theme"))
        .args(args)
        .current_dir(dir)
        .env_clear()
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

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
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

/// A copy of the minimal theme without `templates/404.html`, in `dir/broken`.
fn broken(dir: &Path) -> PathBuf {
    let theme = dir.join("broken");
    copy_dir(&fixtures().join("minimal"), &theme);
    fs::remove_file(theme.join("templates/404.html")).unwrap();
    theme
}

#[test]
fn check_passes_with_the_golden_report() {
    let out = kit(&fixtures(), &["check", "minimal"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(normalise_text(&stdout(&out)), golden("ok.txt"));
    assert!(out.stderr.is_empty());
}

#[test]
fn check_json_equals_the_golden_file() {
    let out = kit(&fixtures(), &["check", "minimal", "--json"]);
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
fn check_strict_fails_on_a_warning() {
    let out = kit(&fixtures(), &["check", "minimal", "--strict"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("warning: assets/screenshot.png"));
}

#[test]
fn check_a_broken_theme_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    broken(dir.path());
    let out = kit(dir.path(), &["check", "broken"]);
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    assert!(text.contains("error: templates/404.html: missing; every theme needs it\n"));
    assert!(text.ends_with("FAILED: the admin would refuse this theme\n"));
}

#[test]
fn check_a_missing_path_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let out = kit(dir.path(), &["check", "nope"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let err = stderr(&out);
    assert!(err.starts_with("error: ") && err.contains("nope"), "{err}");
}

#[test]
fn check_a_packed_zip_passes() {
    let dir = tempfile::tempdir().unwrap();
    let zip = pack_bytes(&walk(&fixtures().join("minimal")).unwrap().files);
    fs::write(dir.path().join("x.zip"), zip).unwrap();
    let out = kit(dir.path(), &["check", "x.zip"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).starts_with("Checking x.zip (zip)\n"));
}

#[test]
fn pack_writes_refuses_to_overwrite_and_forces() {
    let dir = tempfile::tempdir().unwrap();
    let theme = fixtures().join("minimal");
    let theme = theme.to_str().unwrap();

    let out = kit(dir.path(), &["pack", theme]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.starts_with("Wrote minimal-1.0.0.zip ("), "{text}");
    let bytes = fs::read(dir.path().join("minimal-1.0.0.zip")).unwrap();
    let sha = fp_theme::check::check_zip(&bytes).unwrap().sha256;
    assert!(text.ends_with(&format!(", sha256 {sha})\n")), "{text}");

    let again = kit(dir.path(), &["pack", theme]);
    assert_eq!(again.status.code(), Some(2));
    assert!(again.stdout.is_empty());
    let err = stderr(&again);
    assert!(
        err.starts_with("error: ") && err.contains("--force"),
        "{err}"
    );

    let forced = kit(dir.path(), &["pack", theme, "--force"]);
    assert_eq!(forced.status.code(), Some(0), "{}", stderr(&forced));
    assert!(stdout(&forced).starts_with("Wrote "));
}

#[test]
fn pack_out_names_a_folder_or_a_file() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("dist")).unwrap();
    let theme = fixtures().join("minimal");
    let theme = theme.to_str().unwrap();

    let out = kit(dir.path(), &["pack", theme, "--out", "dist"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(dir.path().join("dist/minimal-1.0.0.zip").is_file());

    let out = kit(dir.path(), &["pack", theme, "--out", "dist/x.zip"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).starts_with("Wrote dist/x.zip ("));
    assert!(dir.path().join("dist/x.zip").is_file());
}

#[test]
fn pack_a_broken_theme_prints_the_report_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    broken(dir.path());
    let out = kit(dir.path(), &["pack", "broken"]);
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    assert!(text.starts_with("Checking broken (folder)\n"), "{text}");
    assert!(text.ends_with("FAILED: the admin would refuse this theme\n"));
    let mut left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["broken"]);
}

#[test]
fn pack_a_missing_folder_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let out = kit(dir.path(), &["pack", "nope"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: "));
}

#[test]
fn version_names_the_theme_contract() {
    let out = kit(&fixtures(), &["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        stdout(&out),
        format!(
            "fpost-theme {} (theme contract {CONTRACT_VERSION})\n",
            env!("CARGO_PKG_VERSION")
        )
    );
    assert!(stdout(&out).contains("theme contract 1"));
}

#[test]
fn a_closed_pipe_is_not_a_panic() {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = Command::new(env!("CARGO_BIN_EXE_fpost-theme"))
        .args(["check", "minimal"])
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
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(out.stderr.is_empty());
}

#[test]
fn new_writes_the_starter_and_prints_the_next_steps() {
    let dir = tempfile::tempdir().unwrap();
    let out = kit(dir.path(), &["new", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("cd x\n"), "{text}");
    assert!(text.contains("fpost-theme dev .\n"), "{text}");
    assert!(out.stderr.is_empty());
    let manifest = fs::read_to_string(dir.path().join("x/theme.toml")).unwrap();
    assert!(manifest.contains("name = \"x\""), "{manifest}");

    let out = kit(dir.path(), &["check", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
}

#[test]
fn new_takes_a_name_and_an_absolute_folder() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("My Theme");
    let out = kit(
        dir.path(),
        &["new", target.to_str().unwrap(), "--name", "paper"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let manifest = fs::read_to_string(target.join("theme.toml")).unwrap();
    assert!(manifest.contains("name = \"paper\""), "{manifest}");
}

#[test]
fn new_refuses_a_folder_that_is_not_empty_or_a_bad_name() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("x")).unwrap();
    fs::write(dir.path().join("x/a.txt"), "a").unwrap();
    let out = kit(dir.path(), &["new", "x"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(stderr(&out).starts_with("error: "), "{}", stderr(&out));

    let out = kit(dir.path(), &["new", "Bad Name"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--name"), "{}", stderr(&out));

    let out = kit(dir.path(), &["new", "y", "--name", "default"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(!dir.path().join("y").exists());
}

/// A running `fpost-theme dev`, killed when dropped.
struct Running(std::process::Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The first line `read` gives within 30 seconds.
fn first_line(read: impl std::io::Read + Send + 'static) -> String {
    use std::io::BufRead;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufReader::new(read).read_line(&mut line);
        let _ = tx.send(line);
    });
    rx.recv_timeout(std::time::Duration::from_secs(30))
        .expect("a first line")
}

fn dev(dir: &Path, bind: &str) -> Running {
    Running(
        Command::new(env!("CARGO_BIN_EXE_fpost-theme"))
            .args(["dev", dir.to_str().unwrap(), "--bind", bind])
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    )
}

#[test]
fn dev_serves_on_the_port_it_prints() {
    use std::io::{Read, Write};
    let mut child = dev(&fixtures().join("minimal"), "127.0.0.1:0");
    let line = first_line(child.0.stdout.take().unwrap());
    let addr = line
        .trim_end()
        .strip_prefix("Serving minimal 1.0.0 at http://")
        .and_then(|rest| rest.strip_suffix('/'))
        .unwrap_or_else(|| panic!("{line:?}"));
    let addr: std::net::SocketAddr = addr.parse().unwrap();
    assert!(addr.ip().is_loopback());
    assert_ne!(addr.port(), 0);

    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    assert!(response.contains("<!-- minimal:index.html -->"));

    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 421 "), "{response}");
}

#[test]
fn dev_on_every_interface_warns() {
    let mut child = dev(&fixtures().join("minimal"), "0.0.0.0:0");
    let line = first_line(child.0.stdout.take().unwrap());
    assert!(
        line.starts_with("Serving minimal 1.0.0 at http://0.0.0.0:"),
        "{line}"
    );
    let warning = first_line(child.0.stderr.take().unwrap());
    assert!(warning.starts_with("warning: "), "{warning}");
    assert!(warning.contains("network"), "{warning}");
}

#[test]
fn dev_on_loopback_does_not_warn() {
    let mut child = dev(&fixtures().join("minimal"), "127.0.0.1:0");
    first_line(child.0.stdout.take().unwrap());
    let _ = child.0.kill();
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut child.0.stderr.take().unwrap(), &mut stderr).unwrap();
    assert!(!stderr.contains("warning"), "{stderr}");
}

#[test]
fn dev_refuses_a_missing_folder_or_a_zip() {
    let dir = tempfile::tempdir().unwrap();
    let out = kit(dir.path(), &["dev", "nope", "--bind", "127.0.0.1:0"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: "), "{}", stderr(&out));
    assert!(out.stdout.is_empty());

    fs::write(dir.path().join("t.zip"), "PK").unwrap();
    let out = kit(dir.path(), &["dev", "t.zip", "--bind", "127.0.0.1:0"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: "), "{}", stderr(&out));

    let out = kit(dir.path(), &["dev", ".", "--bind", "not an address"]);
    assert_eq!(out.status.code(), Some(2));
}
