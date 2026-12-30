//! `fpost restore` and the restore lock, run as the binary. The remote is a
//! folder (`FPOST_TEST_REMOTE_DIR`, read only by debug builds).

mod common;

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::*;
use featherpost::services::backup::export::{self, OwnedBackupParts};
use featherpost::services::backup::restore_data::lock_for_restore;
use featherpost::services::backup::run::{RunKind, RunOutcome, run};
use featherpost::services::portfolio;
use featherpost::services::remote::test_support::FsRemote;
use http_body_util::BodyExt;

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
        stdout.contains("Start the blog with `fpost serve`."),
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

/// Store `bytes` as the portfolio's PDF.
async fn put_pdf(app: &TestApp, name: &str, bytes: &[u8]) {
    let admin = featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("upload");
    std::fs::write(&file, bytes).unwrap();
    portfolio::set_pdf(&app.state.portfolio_parts(), &admin, name, &file)
        .await
        .unwrap();
}

#[tokio::test]
async fn restore_brings_back_the_portfolio_and_pdf() {
    const CV: &[u8] = b"%PDF-1.4\n\x00\xff the cv";
    let dir = tempfile::tempdir().unwrap();
    let remote = dir.path().join("remote");
    let app = app_with(S3).await;
    portfolio_post(&app, true).await;
    put_pdf(&app, "Hồ sơ.pdf", CV).await;
    let outcome = run(
        &app.state.backup_parts(),
        &FsRemote::new(remote.clone()),
        RunKind::Manual,
        None,
        jiff::Timestamp::now(),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, RunOutcome::Success { .. }), "{outcome:?}");

    let data = tempfile::tempdir().unwrap();
    let out = fpost(data.path(), &remote, &["restore"], &[]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");

    let restored = app_on(data).await;
    let (status, _, body) = get(&restored, "localhost", "/portfolio").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(ABOUT_TITLE), "{body}");
    assert!(body.contains(r#"href="/portfolio/cv.pdf""#), "{body}");
    let (status, headers, bytes) = get_raw(&restored, "localhost", "/portfolio/cv.pdf").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, CV);
    assert!(
        headers["content-disposition"].contains("H%E1%BB%93%20s%C6%A1.pdf"),
        "{headers:?}"
    );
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
        stderr.contains("wrong passphrase, or the backup was not made with this key"),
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

/// A blog with two posts and two files, backed up once (so it has a chain
/// and sent files), then exported into `file`. Returns the app (its data
/// folder holds the originals) and the export's stamp.
async fn exported(file: &Path, passphrase: Option<&str>) -> (TestApp, String) {
    let mut vars = S3.to_vec();
    if let Some(pass) = passphrase {
        vars.push(("BACKUP_PASSPHRASE", pass));
    }
    let app = app_with(&vars).await;
    for title in ["hello", "again"] {
        sqlx::query("INSERT INTO posts (title) VALUES (?)")
            .bind(title)
            .execute(&app.db.write)
            .await
            .unwrap();
    }
    for (path, body) in [
        ("media/ab/1.jpg", &b"jpeg"[..]),
        ("pages/1/v1/index.html", b"<p>page</p>"),
    ] {
        let path = data_dir(&app).join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
    }
    let remote = FsRemote::new(data_dir(&app).join("remote-bk"));
    let outcome = run(
        &app.state.backup_parts(),
        &remote,
        RunKind::Manual,
        None,
        jiff::Timestamp::now(),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, RunOutcome::Success { .. }), "{outcome:?}");
    // The remote folder is not part of the blog.
    std::fs::remove_dir_all(data_dir(&app).join("remote-bk")).unwrap();

    signed_in(&app).await;
    let admin = featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let job = export::begin(&app.state.backup_parts(), &admin)
        .await
        .unwrap();
    let stamp = job.stamp.clone();
    let parts = OwnedBackupParts {
        db: app.db.clone(),
        cfg: app.state.cfg.clone(),
        progress: app.state.backup_progress.clone(),
    };
    let (tx, body) = export::channel();
    let (outcome, bytes) = tokio::join!(export::run(parts, job, tx, export::STALL_LIMIT), async {
        body.collect().await.unwrap().to_bytes()
    });
    assert!(matches!(outcome, RunOutcome::Success { .. }), "{outcome:?}");
    std::fs::write(file, &bytes).unwrap();
    (app, stamp)
}

async fn scalar(db: &Path, sql: &str) -> i64 {
    use sqlx::Connection as _;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(db)
        .read_only(true);
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let n = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_one(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    n
}

fn mtime(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

#[tokio::test]
async fn restore_from_export_file_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("featherpost-copy.zip");
    let (app, stamp) = exported(&file, None).await;
    let src = data_dir(&app);
    let src_db = src.join("featherpost.db");
    assert_eq!(
        scalar(&src_db, "SELECT COUNT(*) FROM backup_files").await,
        2,
        "the source blog has sent files"
    );
    assert_eq!(
        scalar(
            &src_db,
            "SELECT COUNT(*) FROM settings WHERE key = 'backup_chain'"
        )
        .await,
        1
    );

    let data = dir.path().join("b");
    let file_arg = file.to_string_lossy().into_owned();
    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &file_arg],
        &[],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(
        stdout.contains(&format!("Restoring from {file_arg} into ")),
        "{stdout}"
    );
    assert!(stdout.contains(&stamp), "{stdout}");
    assert!(stdout.contains("2 posts, 2 files"), "{stdout}");

    let db = data.join("featherpost.db");
    assert_eq!(scalar(&db, "SELECT COUNT(*) FROM posts").await, 2);
    for path in ["media/ab/1.jpg", "pages/1/v1/index.html"] {
        assert_eq!(
            std::fs::read(data.join(path)).unwrap(),
            std::fs::read(src.join(path)).unwrap(),
            "{path}"
        );
        assert_eq!(mtime(&data.join(path)), mtime(&src.join(path)), "{path}");
    }
    // The export that made the file was `running` in its snapshot: it ends
    // as a success with its stamp, not left to be marked interrupted.
    let settled = format!(
        "SELECT COUNT(*) FROM backup_runs WHERE kind = 'export' \
         AND status = 'success' AND stamp = '{stamp}' AND finished_at IS NOT NULL"
    );
    assert_eq!(scalar(&db, &settled).await, 1);
    assert_eq!(
        scalar(
            &db,
            "SELECT COUNT(*) FROM backup_runs WHERE status IN ('running', 'interrupted')"
        )
        .await,
        0
    );
    // The chain is forgotten: the next backup starts a new one.
    assert_eq!(scalar(&db, "SELECT COUNT(*) FROM backup_files").await, 0);
    assert_eq!(
        scalar(
            &db,
            "SELECT COUNT(*) FROM settings WHERE key = 'backup_chain'"
        )
        .await,
        0
    );

    // The file sits in the data folder (as in Docker): a second restore
    // is still refused for the blog, not for the file.
    let inside = data.join("featherpost-copy.zip");
    std::fs::copy(&file, &inside).unwrap();
    let inside_arg = inside.to_string_lossy().into_owned();
    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &inside_arg],
        &[],
    );
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("--force"), "{stderr}");
    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &inside_arg, "--force"],
        &[],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("pre-restore-"), "{stdout}");
    assert!(inside.exists(), "the file stays where it was");
}

#[tokio::test]
async fn restore_into_a_fresh_folder_with_the_file_inside() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("b");
    std::fs::create_dir_all(&data).unwrap();
    let file = data.join("featherpost-copy.zip");
    let (_app, _) = exported(&file, None).await;
    let arg = file.to_string_lossy().into_owned();
    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &arg],
        &[],
    );
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(data.join("featherpost.db").exists());
}

#[tokio::test]
async fn check_from_file_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("copy.zip");
    let (_app, stamp) = exported(&file, None).await;
    let data = dir.path().join("b");
    let arg = file.to_string_lossy().into_owned();
    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &arg, "--check"],
        &[],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stdout.contains(&stamp) && stdout.contains("2 posts"),
        "{stdout}"
    );
    assert!(!data.exists(), "--check wrote in the data folder");
}

#[tokio::test]
async fn truncated_file_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("copy.zip");
    let (_app, _) = exported(&file, None).await;
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
    let data = dir.path().join("b");
    let arg = file.to_string_lossy().into_owned();
    for extra in [&[][..], &["--check"]] {
        let mut args = vec!["restore", "--file", &arg];
        args.extend_from_slice(extra);
        let out = fpost(&data, &dir.path().join("none"), &args, &[]);
        let (_, stderr) = text(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            stderr.contains("not a Featherpost export") && !stderr.contains("không phải"),
            "{stderr}"
        );
        assert!(!data.exists(), "{args:?} touched the data folder");
    }
}

#[tokio::test]
async fn tampered_pack_fails_check() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("copy.zip");
    let (_app, stamp) = exported(&file, None).await;
    let pack = format!("packs/{stamp}-1.zip");
    let at = {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&file).unwrap()).unwrap();
        let entry = zip.by_name(&pack).unwrap();
        entry.data_start().unwrap() + entry.size() / 2
    };
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[at as usize] ^= 0xff;
    std::fs::write(&file, &bytes).unwrap();

    let data = dir.path().join("b");
    let arg = file.to_string_lossy().into_owned();
    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &arg, "--check"],
        &[],
    );
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr.contains(&pack) && stderr.contains("SHA-256"),
        "{stderr}"
    );
    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &arg],
        &[],
    );
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("SHA-256"), "{stderr}");
    assert!(!data.join("featherpost.db").exists());
    assert!(!data.join("media").exists());
}

#[test]
fn file_conflicts_with_from_list_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["restore", "--file", "x.zip", "--from", "s3"][..],
        &["restore", "--file", "x.zip", "--list"],
        &[
            "restore",
            "--file",
            "x.zip",
            "--snapshot",
            "20261212T090200Z",
        ],
    ] {
        let out = fpost(&dir.path().join("b"), &dir.path().join("r"), args, &[]);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        // Refused by clap's conflict rule, not by some other usage error.
        let (_, stderr) = text(&out);
        assert!(stderr.contains("cannot be used with"), "{args:?}: {stderr}");
    }
}

#[tokio::test]
async fn encrypted_file_needs_passphrase() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("copy.zip");
    let (_app, _) = exported(&file, Some(PASS)).await;
    let data = dir.path().join("b");
    let arg = file.to_string_lossy().into_owned();

    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &arg],
        &[],
    );
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr.contains("the backup is encrypted: set BACKUP_PASSPHRASE"),
        "{stderr}"
    );
    assert!(!data.join("featherpost.db").exists());

    let out = fpost(
        &data,
        &dir.path().join("none"),
        &["restore", "--file", &arg],
        &[("BACKUP_PASSPHRASE", PASS)],
    );
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains(PASS));
    assert_eq!(
        scalar(&data.join("featherpost.db"), "SELECT COUNT(*) FROM posts").await,
        2
    );
}

#[test]
fn a_second_server_on_the_same_data_folder_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("b");
    let _held = featherpost::services::backup::restore_data::lock_single_server(&data).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_fpost"))
        .arg("serve")
        .stdin(Stdio::null())
        .env("DATA_DIR", &data)
        .env("DEPLOY_MODE", "local")
        .env("BIND_ADDR", "127.0.0.1:0")
        .env("RUST_LOG", "warn")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("another `fpost serve`"), "{stderr}");
    assert!(!data.join("featherpost.db").exists());
    // A second lock from this process is refused the same way.
    assert!(featherpost::services::backup::restore_data::lock_single_server(&data).is_err());
}
