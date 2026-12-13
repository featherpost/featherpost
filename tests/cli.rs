use std::io::Write;
use std::process::{Command, Stdio};

fn create_admin(dir: &std::path::Path, stdin: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_fpost"))
        .args(["create-admin", "--username", "a@b.test"])
        .env("DATA_DIR", dir)
        .env("DEPLOY_MODE", "local")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn create_admin_then_reset() {
    let dir = tempfile::tempdir().unwrap();
    let first = create_admin(dir.path(), "correct horse battery staple\n");
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(String::from_utf8_lossy(&first.stdout).contains("Administrator created."));

    let second = create_admin(dir.path(), "another long passphrase\n");
    assert!(second.status.success());
    let said = String::from_utf8_lossy(&second.stdout);
    assert!(said.contains("Password reset"));
    // Still an active administrator: nothing more to say.
    assert!(!said.contains("Note:"), "{said}");
}

#[test]
fn create_admin_rejects_weak_password() {
    let dir = tempfile::tempdir().unwrap();
    let out = create_admin(dir.path(), "short\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("at least 12 characters"));
}

#[test]
fn create_admin_refuses_a_mistyped_username() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        create_admin(dir.path(), "correct horse battery staple\n")
            .status
            .success()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_fpost"))
        .args(["create-admin", "--username", "a@b.tset"])
        .env("DATA_DIR", dir.path())
        .env("DEPLOY_MODE", "local")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"another long passphrase\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("a@b.test"));
}
