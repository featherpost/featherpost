//! `fpost restore` and the restore lock, run as the binary. The remote is a
//! folder (`FPOST_TEST_REMOTE_DIR`, read only by debug builds).

mod common;

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::*;
use featherpost::services::backup::remote::test_support::FsRemote;
use featherpost::services::backup::restore::lock_for_restore;
use featherpost::services::backup::run::{RunKind, RunOutcome, run};

const S3: &[(&str, &str)] = &[
    ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
    ("BACKUP_S3_BUCKET", "b"),
    ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
    ("BACKUP_S3_SECRET_KEY", "secret-key"),
];

const PASS: &str = "a passphrase of words";

/// A blog with one post and one file, backed up into `remote`; returns the
/// backup's stamp.
async fn backed_up(remote: &Path, passphrase: Option<&str>) -> String {
    let mut vars = S3.to_vec();
    if let Some(pass) = passphrase {
        vars.push(("BACKUP_PASSPHRASE", pass));
    }
    let app = app_with(&vars).await;
    sqlx::query("INSERT INTO posts (title) VALUES ('hello')")
        .execute(&app.db.write)
        .await
        .unwrap();
    let file = data_dir(&app).join("media/ab/1.jpg");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"jpeg").unwrap();
    let remote = FsRemote::new(remote.to_path_buf());
    let outcome = run(
        &app.state.backup_parts(),
        &remote,
        RunKind::Manual,
        None,
        jiff::Timestamp::now(),
    )
    .await
    .unwrap();
    match outcome {
        RunOutcome::Success { stamp, .. } => stamp,
        other => panic!("expected a backup, got {other:?}"),
    }
}

fn fpost(data: &Path, remote: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fpost"));
    cmd.args(args)
        .env("DATA_DIR", data)
        .env("DEPLOY_MODE", "local")
        .env("RUST_LOG", "warn")
        .env("FPOST_TEST_REMOTE_DIR", remote)
        .env_remove("BACKUP_PASSPHRASE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in S3.iter().chain(env) {
        cmd.env(key, value);
    }
    cmd.output().unwrap()
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[tokio::test]
async fn restore_lists_checks_restores_and_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let remote = dir.path().join("remote");
    let stamp = backed_up(&remote, None).await;
    let data = dir.path().join("b");

    let out = fpost(&data, &remote, &["restore", "--list"], &[]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let row = stdout.lines().find(|l| l.starts_with(&stamp)).unwrap();
    assert!(row.trim_end().ends_with("no"), "{stdout}");

    let out = fpost(&data, &remote, &["restore", "--check"], &[]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stdout.contains(&stamp) && stdout.contains("1 post"),
        "{stdout}"
    );
    assert!(!data.exists(), "--check wrote in the data folder");

    let out = fpost(&data, &remote, &["restore"], &[]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains(&stamp), "{stdout}");
    assert!(
        stdout.contains("Khởi động blog bằng `fpost serve`"),
        "{stdout}"
    );
    assert_eq!(std::fs::read(data.join("media/ab/1.jpg")).unwrap(), b"jpeg");
    assert!(data.join("featherpost.db").exists());

    // A second restore is refused: the blog is there now.
    let out = fpost(&data, &remote, &["restore"], &[]);
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("--force"), "{stderr}");

    let out = fpost(&data, &remote, &["restore", "--force"], &[]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("pre-restore-"), "{stdout}");

    let out = fpost(
        &data,
        &remote,
        &["restore", "--snapshot", "20200101T000000Z", "--check"],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
}

#[tokio::test]
async fn restore_of_an_encrypted_backup_needs_the_passphrase() {
    let dir = tempfile::tempdir().unwrap();
    let remote = dir.path().join("remote");
    backed_up(&remote, Some(PASS)).await;
    let data = dir.path().join("b");

    // Not a terminal, no variable: a clear stop.
    let out = fpost(&data, &remote, &["restore"], &[]);
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("BACKUP_PASSPHRASE"), "{stderr}");
    assert!(!data.join("featherpost.db").exists());

    let out = fpost(
        &data,
        &remote,
        &["restore"],
        &[("BACKUP_PASSPHRASE", "not the right one")],
    );
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr.contains("sai passphrase hoặc bản sao không phải của khóa này"),
        "{stderr}"
    );
    assert!(!stderr.contains("not the right one"));
    assert!(!data.join("featherpost.db").exists());

    let out = fpost(&data, &remote, &["restore"], &[("BACKUP_PASSPHRASE", PASS)]);
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(data.join("featherpost.db").exists());

    // An existing blog is refused before the passphrase is asked for.
    let out = fpost(&data, &remote, &["restore"], &[]);
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("--force"), "{stderr}");
    assert!(!stderr.contains("BACKUP_PASSPHRASE"), "{stderr}");
}

#[test]
fn restore_usage_errors_exit_2() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["restore", "--list", "--force"][..],
        &["restore", "--check", "--force"],
        &["restore", "--from", "ftp"],
    ] {
        let out = fpost(&dir.path().join("b"), &dir.path().join("r"), args, &[]);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn serve_refuses_while_restore_lock_held() {
    for args in [
        &["serve"][..],
        &["migrate"],
        &["create-admin", "--username", "a@b.test"],
    ] {
        refuses_while_locked(args);
    }
}

fn refuses_while_locked(args: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("b");
    let _held = lock_for_restore(&data).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_fpost"))
        .args(args)
        .stdin(Stdio::null())
        .env("DATA_DIR", &data)
        .env("DEPLOY_MODE", "local")
        .env("BIND_ADDR", "127.0.0.1:0")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("{args:?} started while the restore lock was held");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let out = child.wait_with_output().unwrap();
    assert_eq!(status.code(), Some(1), "{args:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("fpost restore"), "{args:?}: {stderr}");
    // Nothing was created: the server stopped before opening the database.
    assert!(!data.join("featherpost.db").exists());
}
