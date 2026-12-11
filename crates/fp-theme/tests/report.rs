//! The check report: golden text and JSON output (shared with both
//! binaries' CLI tests), exit codes and warnings.
//!
//! `UPDATE_GOLDEN=1 cargo test -p fp-theme --test report` rewrites the
//! golden files.

use std::fs;
use std::path::{Path, PathBuf};

use fp_theme::report::{Input, Report, check_path};

fn minimal() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal")
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// A copy of the minimal theme in a temporary folder.
fn copy_minimal() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&minimal(), dir.path());
    dir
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

fn edit(root: &Path, path: &str, change: impl FnOnce(String) -> String) {
    let path = root.join(path);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(path, change(text)).unwrap();
}

fn folder(dir: &Path, label: &str) -> Report {
    check_path(&Input::Folder(dir.to_path_buf()), label).unwrap()
}

/// The zip size changes with the zip library: every run of digits and dots
/// after `zip       ` becomes `<n>`.
fn normalise_text(text: &str) -> String {
    const MARK: &str = "zip       ";
    text.lines()
        .map(|line| match line.find(MARK) {
            Some(at) => {
                let (head, rest) = line.split_at(at + MARK.len());
                let size = rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
                format!("{head}<n>{size}")
            }
            None => line.to_string(),
        })
        .map(|line| line + "\n")
        .collect()
}

fn normalise_json(mut json: serde_json::Value) -> serde_json::Value {
    if let Some(zip) = json.pointer_mut("/stats/zip_bytes")
        && zip.is_number()
    {
        *zip = 0.into();
    }
    json
}

fn golden_text(name: &str, report: &Report) {
    let actual = normalise_text(&report.to_text());
    let path = golden_dir().join(format!("{name}.txt"));
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        fs::write(&path, &actual).unwrap();
    }
    let expected = fs::read_to_string(&path).unwrap();
    assert_eq!(actual, expected, "{name}.txt (UPDATE_GOLDEN=1 rewrites)");
}

fn golden_json(name: &str, report: &Report) {
    let actual = normalise_json(report.to_json());
    let path = golden_dir().join(format!("{name}.json"));
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        fs::write(&path, serde_json::to_string_pretty(&actual).unwrap() + "\n").unwrap();
    }
    let expected: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(actual, expected, "{name}.json (UPDATE_GOLDEN=1 rewrites)");
}

#[test]
fn ok_golden() {
    let report = folder(&minimal(), "minimal");
    assert!(report.ok(), "{}", report.to_text());
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(report.warnings[0].code, "no_screenshot");
    assert!(report.checked.is_some() && report.zip.is_some());
    golden_text("ok", &report);
    golden_json("ok", &report);
}

#[test]
fn undefined_var_golden() {
    let dir = copy_minimal();
    edit(dir.path(), "templates/tags.html", |t| {
        t.replacen("<h1>{{ t(\"tags\") }}</h1>", "<h1>{{ nope }}</h1>", 1)
    });
    let report = folder(dir.path(), "undefined-var");
    assert!(!report.ok());
    let error = report.error.as_ref().unwrap();
    assert_eq!(error.code, "theme_invalid");
    assert_eq!(error.path.as_deref(), Some("templates/tags.html"));
    assert_eq!(error.line, Some(2));
    let excerpt = error.excerpt.as_ref().unwrap();
    assert_eq!(
        excerpt.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(excerpt[1].1, "<h1>{{ nope }}</h1>");
    golden_text("undefined-var", &report);
    golden_json("undefined-var", &report);
}

#[test]
fn script_golden() {
    let dir = copy_minimal();
    edit(dir.path(), "templates/base.html", |t| {
        t.replacen("</head>", "<script>alert(1)</script></head>", 1)
    });
    let report = folder(dir.path(), "script");
    assert_eq!(report.error.as_ref().unwrap().code, "theme_invalid");
    golden_text("script", &report);
}

#[test]
fn too_many_golden() {
    let dir = copy_minimal();
    for i in 0..488 {
        fs::write(dir.path().join(format!("assets/f{i:03}.txt")), "x").unwrap();
    }
    let report = folder(dir.path(), "too-many");
    assert_eq!(report.error.as_ref().unwrap().code, "zip_too_many");
    assert!(report.zip.is_none(), "stopped before zipping");
    golden_text("too-many", &report);
}

#[test]
fn not_zip_golden() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("not-zip.zip");
    fs::write(&path, "this is text, not a zip\n").unwrap();
    let report = check_path(&Input::from_path(&path).unwrap(), "not-zip.zip").unwrap();
    assert_eq!(report.kind, "zip");
    assert_eq!(report.error.as_ref().unwrap().code, "zip_not_zip");
    assert!(report.theme.is_none());
    assert_eq!(report.to_json()["stats"]["files"], serde_json::Value::Null);
    golden_text("not-zip", &report);
}

#[test]
fn exit_codes() {
    let report = folder(&minimal(), "minimal");
    assert_eq!(report.exit_code(false), 0);
    assert_eq!(report.exit_code(true), 1, "--strict and a warning");

    let dir = copy_minimal();
    fs::remove_file(dir.path().join("templates/404.html")).unwrap();
    let broken = folder(dir.path(), "broken");
    assert_eq!(broken.exit_code(false), 1);
    assert_eq!(broken.exit_code(true), 1);
}

#[test]
fn a_21_mib_asset_makes_the_zip_too_large() {
    let dir = copy_minimal();
    // Random bytes do not compress (and png is stored anyway).
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut data = vec![0u8; 21 * 1024 * 1024];
    for chunk in data.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes()[..chunk.len()]);
    }
    fs::write(dir.path().join("assets/big.png"), data).unwrap();
    let report = folder(dir.path(), "big");
    let error = report.error.as_ref().unwrap();
    assert_eq!(error.code, "theme_too_large");
    assert!(
        report
            .to_text()
            .contains("error: theme zip larger than 20 MiB")
    );
}

#[test]
fn a_missing_string_warns_once_per_language() {
    let dir = copy_minimal();
    edit(dir.path(), "templates/index.html", |t| {
        t.replacen("<h1>", "<p>{{ t('nope') }}</p><h1>", 1)
    });
    let report = folder(dir.path(), "missing");
    assert!(report.ok(), "{}", report.to_text());
    let missing: Vec<(Option<&str>, &str)> = report
        .warnings
        .iter()
        .filter(|w| w.code == "missing_string")
        .map(|w| (w.path.as_deref(), w.message.as_str()))
        .collect();
    assert_eq!(missing.len(), 2, "{missing:?}");
    assert_eq!(missing[0].0, Some("locales/en.toml"));
    assert_eq!(missing[1].0, Some("locales/vi.toml"));
    assert!(missing.iter().all(|(_, m)| m.contains("\"nope\"")));
}

#[test]
fn license_and_readme_warnings() {
    let dir = copy_minimal();
    fs::remove_file(dir.path().join("LICENSE")).unwrap();
    fs::remove_file(dir.path().join("README.md")).unwrap();
    let report = folder(dir.path(), "bare");
    let codes: Vec<&str> = report.warnings.iter().map(|w| w.code).collect();
    assert_eq!(codes, ["no_screenshot", "no_license", "no_readme"]);
}

#[test]
fn json_has_every_key_with_nulls() {
    let report = folder(&minimal(), "minimal");
    let json = report.to_json();
    let keys: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    for key in [
        "format", "input", "kind", "ok", "theme", "stats", "errors", "warnings", "skipped",
    ] {
        assert!(keys.contains(&key), "{key} in {keys:?}");
    }
    assert_eq!(json["format"], 1);
    assert_eq!(json["errors"], serde_json::json!([]));
    for key in [
        "files",
        "unpacked_bytes",
        "zip_bytes",
        "sample_renders",
        "limits",
    ] {
        assert!(json["stats"].get(key).is_some(), "stats.{key}");
    }

    let dir = copy_minimal();
    edit(dir.path(), "templates/tags.html", |t| {
        t.replacen("<h1>{{ t(\"tags\") }}</h1>", "<h1>{{ nope }}</h1>", 1)
    });
    let json = folder(dir.path(), "x").to_json();
    let error = &json["errors"][0];
    for key in ["code", "path", "line", "message", "sample"] {
        assert!(error.get(key).is_some(), "errors[0].{key}");
    }
    assert!(json["stats"]["sample_renders"].is_null());

    // A warning without a path still has the key.
    let warning = &folder(&minimal(), "minimal").to_json()["warnings"][0];
    for key in ["code", "path", "message"] {
        assert!(warning.get(key).is_some(), "warnings[0].{key}");
    }
}

#[test]
fn input_from_path() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(Input::from_path(&minimal()), Ok(Input::Folder(_))));
    let zip = dir.path().join("T.ZIP");
    fs::write(&zip, "x").unwrap();
    assert!(matches!(Input::from_path(&zip), Ok(Input::Zip(_))));
    let text = dir.path().join("t.txt");
    fs::write(&text, "x").unwrap();
    assert!(Input::from_path(&text).is_err());
    assert!(Input::from_path(&dir.path().join("missing")).is_err());
}

#[test]
fn skipped_files_are_listed() {
    let dir = copy_minimal();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".git/HEAD"), "x").unwrap();
    fs::write(dir.path().join(".DS_Store"), "x").unwrap();
    let report = folder(dir.path(), "skips");
    assert!(
        report
            .to_text()
            .contains("skipped: .DS_Store, .git/ (1 file)\n")
    );
    assert_eq!(
        report.to_json()["skipped"],
        serde_json::json!([".DS_Store", ".git/"])
    );
}

#[test]
fn a_wrapped_folder_reports_as_the_check_sees_it() {
    // `outer/inner/<theme>`: the zip's shared top folder `inner/` is
    // stripped by the check, so the report must strip it too.
    let outer = tempfile::tempdir().unwrap();
    let theme = outer.path().join("inner");
    copy_dir(&minimal(), &theme);
    edit(&theme, "templates/index.html", |t| {
        t.replacen("<h1>", "<h1 onclick=\"x()\">", 1)
    });
    let report = folder(outer.path(), "outer");
    let error = report.error.as_ref().unwrap();
    assert_eq!(error.path.as_deref(), Some("templates/index.html"));
    assert_eq!(error.line, Some(2));
    assert!(error.excerpt.is_some(), "excerpt of the stripped path");
    assert_eq!(report.theme.as_ref().unwrap().name, "minimal");
    let codes: Vec<&str> = report.warnings.iter().map(|w| w.code).collect();
    assert_eq!(codes, ["no_screenshot"]);
    assert!(report.to_text().contains("    2 | <h1 onclick=\"x()\">"));
}

#[test]
fn control_characters_in_the_source_line_are_masked() {
    let dir = copy_minimal();
    edit(dir.path(), "templates/tags.html", |t| {
        t.replacen(
            "<h1>{{ t(\"tags\") }}</h1>",
            "<h1>\u{1b}[31m\u{7}{{ nope }}\tx</h1>",
            1,
        )
    });
    let text = folder(dir.path(), "esc").to_text();
    assert!(
        !text.contains('\u{1b}') && !text.contains('\u{7}'),
        "{text:?}"
    );
    assert!(
        text.contains("    2 | <h1>?[31m?{{ nope }}\tx</h1>\n"),
        "{text}"
    );
}

struct Failing(std::io::ErrorKind);

impl std::io::Write for Failing {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(self.0.into())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn write_report_prints_text_or_json_and_ignores_a_closed_pipe() {
    use fp_theme::report::write_report;

    let report = folder(&minimal(), "minimal");
    let mut text = Vec::new();
    write_report(&mut text, &report, false).unwrap();
    assert_eq!(String::from_utf8(text).unwrap(), report.to_text());

    let mut json = Vec::new();
    write_report(&mut json, &report, true).unwrap();
    let json = String::from_utf8(json).unwrap();
    assert!(json.ends_with("}\n"));
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, report.to_json());

    let broken = std::io::ErrorKind::BrokenPipe;
    assert!(write_report(&mut Failing(broken), &report, false).is_ok());
    let other = std::io::ErrorKind::PermissionDenied;
    assert!(write_report(&mut Failing(other), &report, false).is_err());
}

#[test]
fn a_base_without_head_end_warns_no_head_end() {
    let dir = copy_minimal();
    edit(dir.path(), "templates/base.html", |t| {
        t.replace("</head>", "")
    });
    let report = folder(dir.path(), "headless");
    assert!(report.ok(), "{}", report.to_text());
    let found: Vec<_> = report
        .warnings
        .iter()
        .filter(|w| w.code == "no_head_end")
        .collect();
    assert!(!found.is_empty(), "{}", report.to_text());
    assert!(
        found[0].message.contains("no </head> in"),
        "{}",
        found[0].message
    );
    assert!(
        found[0]
            .message
            .contains("the blog's fonts cannot be added")
    );
    let clean = folder(&minimal(), "minimal");
    assert!(clean.warnings.iter().all(|w| w.code != "no_head_end"));
}

#[test]
fn a_head_end_only_inside_a_comment_warns_no_head_end() {
    let dir = copy_minimal();
    edit(dir.path(), "templates/base.html", |t| {
        t.replace("</head>", "<!-- </head> -->")
    });
    let report = folder(dir.path(), "commented");
    assert!(report.ok(), "{}", report.to_text());
    assert!(
        report.warnings.iter().any(|w| w.code == "no_head_end"),
        "{}",
        report.to_text()
    );
}
