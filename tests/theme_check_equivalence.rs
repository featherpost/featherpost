//! The check and the upload cannot disagree: for each broken variant of the
//! minimal theme, `check_path` on the folder and `themes::install` of the
//! packed zip both refuse, with the same code (the install key without
//! `error.`) and the same detail.

mod common;

use std::fs;
use std::path::Path;

use common::*;
use featherpost::repo;
use featherpost::services::users::User;
use featherpost::services::{ServiceError, staging, themes};
use fp_theme::folder::walk;
use fp_theme::pack::pack_bytes;
use fp_theme::report::{Finding, Input, check_path};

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

fn edit(root: &Path, path: &str, from: &str, to: &str) {
    let path = root.join(path);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(from), "{from:?} in {}", path.display());
    fs::write(path, text.replacen(from, to, 1)).unwrap();
}

type Breakage = (&'static str, fn(&Path));

fn breakages() -> Vec<Breakage> {
    vec![
        ("missing 404", |d| {
            fs::remove_file(d.join("templates/404.html")).unwrap()
        }),
        ("script", |d| {
            edit(
                d,
                "templates/base.html",
                "</head>",
                "<script>x()</script></head>",
            )
        }),
        ("onclick", |d| {
            edit(d, "templates/index.html", "<h1>", "<h1 onclick=\"x()\">")
        }),
        ("js asset", |d| {
            fs::write(d.join("assets/app.js"), "x()").unwrap()
        }),
        ("stray file", |d| {
            fs::write(d.join("notes.md"), "notes").unwrap()
        }),
        ("bad option type", |d| {
            edit(d, "theme.toml", "type = \"boolean\"", "type = \"number\"")
        }),
        ("undefined var", |d| {
            edit(d, "templates/tags.html", "{{ t(\"tags\") }}", "{{ nope }}")
        }),
        ("key only in en", |d| {
            edit(
                d,
                "locales/en.toml",
                "\"home\" = \"Home\"",
                "\"home\" = \"Home\"\n\"extra\" = \"Extra\"",
            )
        }),
        ("reserved name", |d| {
            edit(d, "theme.toml", "name = \"minimal\"", "name = \"default\"")
        }),
        ("short version", |d| {
            edit(d, "theme.toml", "version = \"1.0.0\"", "version = \"1.0\"")
        }),
    ]
}

async fn admin(app: &TestApp) -> User {
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn install(app: &TestApp, user: &User, zip: &[u8]) -> (&'static str, Option<String>) {
    match themes::install(
        &app.state.theme_parts(),
        user,
        zip,
        staging::upload_permit().await,
    )
    .await
    {
        Err(ServiceError::Refused { key, detail }) => (key, detail),
        Err(other) => panic!("expected a refusal, got {other:?}"),
        Ok(installed) => panic!("installed {}", installed.key),
    }
}

/// The install detail the finding stands for: `ThemeLoadError`'s display
/// for a theme refusal, the path for an archive refusal.
fn detail(finding: &Finding) -> Option<String> {
    if finding.code != "theme_invalid" {
        return finding.path.clone();
    }
    let mut text = String::new();
    if let Some(path) = &finding.path {
        text.push_str(&format!("{path}: "));
    }
    if let Some(line) = finding.line {
        text.push_str(&format!("line {line}: "));
    }
    text.push_str(&finding.message);
    if let Some(sample) = &finding.sample {
        text.push_str(&format!(" [sample: {sample}]"));
    }
    Some(text)
}

fn minimal() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/fp-theme/tests/fixtures/minimal")
}

#[tokio::test]
async fn check_and_install_refuse_alike() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    for (name, break_it) in breakages() {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(&minimal(), dir.path());
        break_it(dir.path());

        let report = check_path(&Input::Folder(dir.path().to_path_buf()), name).unwrap();
        let finding = report
            .error
            .as_ref()
            .unwrap_or_else(|| panic!("{name}: check passed"));
        let zip = pack_bytes(&walk(dir.path()).unwrap().files);
        let (key, install_detail) = install(&app, &user, &zip).await;

        assert_eq!(key, format!("error.{}", finding.code), "{name}");
        assert_eq!(detail(finding), install_detail, "{name}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_is_refused_alike() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    copy_dir(&minimal(), dir.path());
    std::os::unix::fs::symlink("style.css", dir.path().join("assets/link.css")).unwrap();
    let report = check_path(&Input::Folder(dir.path().to_path_buf()), "link").unwrap();
    let finding = report.error.as_ref().unwrap();
    assert_eq!(finding.code, "zip_link");

    // The walk refuses before packing, so the upload gets the zip a
    // generic tool would make: the files plus the link entry.
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for (path, bytes) in walk(&minimal()).unwrap().files {
        zip.start_file(path, options).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.add_symlink("assets/link.css", "style.css", options)
        .unwrap();
    let zip = zip.finish().unwrap().into_inner();

    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let (key, install_detail) = install(&app, &user, &zip).await;
    assert_eq!(key, format!("error.{}", finding.code));
    assert_eq!(detail(finding), install_detail);
}
