//! The starter theme (`crates/fp-theme-kit/starter/`) and `new_theme`: the
//! starter passes the admin's checks with no warning at all,
//! the embedded copy equals the folder, it loads nothing remote and runs
//! no script, and `new_theme` writes a theme that passes too.

use std::fs;
use std::path::{Path, PathBuf};

use fp_theme::folder::walk;
use fp_theme::pack::pack_bytes;
use fp_theme::report::{Input, Report, check_path};
use fp_theme::{CHECK_FRAME_BASE, SiteLanguage, Theme};
use fp_theme_kit::starter::{NewError, STARTER, new_theme};

fn starter_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("starter")
}

fn check(dir: &Path) -> Report {
    check_path(&Input::Folder(dir.to_path_buf()), "theme").unwrap()
}

fn warning_codes(report: &Report) -> Vec<&'static str> {
    report.warnings.iter().map(|w| w.code).collect()
}

fn starter_theme() -> Theme {
    let report = check(&starter_dir());
    assert!(report.ok(), "{}", report.to_text());
    report.checked.unwrap().theme
}

fn starter_manifest() -> String {
    fs::read_to_string(starter_dir().join("theme.toml")).unwrap()
}

#[test]
fn the_starter_passes_with_no_warning() {
    let report = check(&starter_dir());
    assert!(report.ok(), "{}", report.to_text());
    assert!(warning_codes(&report).is_empty(), "{}", report.to_text());
    assert_eq!(report.exit_code(true), 0, "{}", report.to_text());
    // A developer's own dot-files (a Finder .DS_Store) are skipped and fine.
    let skipped: Vec<_> = report
        .skipped
        .iter()
        .filter(|path| !path.split('/').any(|seg| seg.starts_with('.')))
        .collect();
    assert!(skipped.is_empty(), "{skipped:?}");
    let theme = report.theme.unwrap();
    assert_eq!(theme.name, "starter");
    assert_eq!(theme.version, "1.0.0");
    assert_eq!(theme.options, 4);
}

#[test]
fn the_manifest_has_the_agreed_values() {
    let manifest = starter_manifest();
    for line in [
        "name = \"starter\"",
        "version = \"1.0.0\"",
        "featherpost = \"1\"",
        "license = \"AGPL-3.0-only\"",
    ] {
        assert!(
            manifest.lines().any(|l| l.starts_with(line)),
            "theme.toml lacks {line}"
        );
    }
    let theme = starter_theme();
    let options: Vec<(&str, serde_json::Value)> = theme
        .options()
        .iter()
        .map(|o| (o.key.as_str(), o.default.clone()))
        .collect();
    assert_eq!(
        options,
        [
            ("accent", serde_json::json!("#15171c")),
            ("width", serde_json::json!("narrow")),
            ("show_reading_time", serde_json::json!(true)),
            ("footer_note", serde_json::json!("")),
        ]
    );
}

#[test]
fn the_embedded_starter_equals_the_folder() {
    let walked = walk(&starter_dir()).unwrap();
    let folder: Vec<(&str, &[u8])> = walked
        .files
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.as_ref()))
        .collect();
    assert_eq!(STARTER.to_vec(), folder);
}

#[test]
fn the_starter_loads_nothing_remote_and_runs_no_script() {
    for (path, bytes) in STARTER {
        let Ok(text) = std::str::from_utf8(bytes) else {
            continue;
        };
        let lower = text.to_ascii_lowercase();
        for needle in ["<script", "src=\"http", "url(http", "@import"] {
            assert!(!lower.contains(needle), "{path} contains {needle}");
        }
        for tag in lower.split("<link").skip(1) {
            let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
            assert!(!tag.contains("href=\"http"), "{path}: <link{tag}>");
        }
    }
}

#[test]
fn the_packed_starter_is_small() {
    let walked = walk(&starter_dir()).unwrap();
    let zip = pack_bytes(&walked.files);
    assert!(zip.len() <= 256 * 1024, "{} bytes", zip.len());
}

#[test]
fn the_screenshot_is_1280_by_800_and_small() {
    let png = fs::read(starter_dir().join("assets/screenshot.png")).unwrap();
    assert!(png.len() <= 150 * 1024, "{} bytes", png.len());
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&png[12..16], b"IHDR");
    let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
    assert_eq!((width, height), (1280, 800));
}

#[test]
fn every_option_is_used_by_a_template() {
    let theme = starter_theme();
    let templates: String = STARTER
        .iter()
        .filter(|(path, _)| path.starts_with("templates/"))
        .map(|(_, bytes)| std::str::from_utf8(bytes).unwrap())
        .collect();
    for option in theme.options() {
        let used = format!("options.{}", option.key);
        assert!(templates.contains(&used), "no template reads {used}");
    }
}

#[test]
fn the_wide_width_changes_the_page() {
    let theme = starter_theme();
    let render = |saved: serde_json::Value| {
        let options = theme.resolve_options(&saved);
        theme
            .render_sample(
                "home",
                SiteLanguage::En,
                true,
                None,
                &options,
                CHECK_FRAME_BASE,
            )
            .unwrap()
    };
    let narrow = render(serde_json::Value::Null);
    let wide = render(serde_json::json!({ "width": "wide" }));
    assert_ne!(narrow, wide);
    assert!(narrow.contains("width-narrow"));
    assert!(wide.contains("width-wide"));
}

/// The second button shows only with a PDF.
fn html_has_print_page(html: &str) -> bool {
    html.contains("about-print")
}

#[test]
fn the_about_page_shows_both_buttons() {
    let theme = starter_theme();
    let options = theme.resolve_options(&serde_json::Value::Null);
    let render = |id: &str, language| {
        theme
            .render_sample(id, language, true, None, &options, CHECK_FRAME_BASE)
            .unwrap()
    };
    let text = render("about", SiteLanguage::En);
    // The owner's label of the sample, escaped, and the print version.
    assert!(text.contains("Tải CV &lt;PDF&gt;</a>"), "{text}");
    assert!(text.contains("about-print"), "{text}");
    assert!(text.contains("Print page</a>"), "{text}");
    assert!(!html_has_print_page(&render(
        "about-html",
        SiteLanguage::En
    )));
    assert!(text.contains("aria-current=\"page\">About</a>"), "{text}");
    let html = render("about-html", SiteLanguage::Vi);
    assert!(html.contains("In &#x2f; Lưu PDF"), "{html}");
    assert!(html.contains("<h1>Giới thiệu</h1>"), "{html}");
    // A preview's button has no address.
    let preview = render("about-preview", SiteLanguage::En);
    assert!(preview.contains("aria-disabled=\"true\""), "{preview}");
    assert!(!preview.contains("\"none\""), "{preview}");
}

#[test]
fn new_theme_writes_a_renamed_starter_that_passes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("my-blog");
    let name = new_theme(&dir, None).unwrap();
    assert_eq!(name, "my-blog");

    for (path, bytes) in STARTER {
        let written = fs::read(dir.join(path)).unwrap();
        if *path == "theme.toml" {
            let expected = starter_manifest()
                .replacen("name = \"starter\"", "name = \"my-blog\"", 1)
                .replacen("version = \"1.0.0\"", "version = \"0.1.0\"", 1);
            assert_eq!(String::from_utf8(written).unwrap(), expected);
        } else {
            assert_eq!(&written[..], *bytes, "{path}");
        }
    }
    assert_eq!(walk(&dir).unwrap().files.len(), STARTER.len());

    let report = check(&dir);
    assert!(report.ok(), "{}", report.to_text());
    assert!(warning_codes(&report).is_empty(), "{}", report.to_text());
    let theme = report.theme.unwrap();
    assert_eq!(theme.name, "my-blog");
    assert_eq!(theme.version, "0.1.0");
}

#[test]
fn new_theme_takes_name_and_an_empty_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("My Blog");
    fs::create_dir(&dir).unwrap();
    let name = new_theme(&dir, Some("paper")).unwrap();
    assert_eq!(name, "paper");
    let report = check(&dir);
    assert!(report.ok(), "{}", report.to_text());
    assert_eq!(report.theme.unwrap().name, "paper");
}

#[test]
fn new_theme_refuses_a_folder_that_is_not_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("taken");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("notes.txt"), "mine").unwrap();
    let err = new_theme(&dir, None).unwrap_err();
    assert!(matches!(err, NewError::NotEmpty(_)), "{err:?}");
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().contains("not empty"), "{err}");
    // Nothing was added or changed.
    let names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["notes.txt"]);
    assert_eq!(fs::read_to_string(dir.join("notes.txt")).unwrap(), "mine");
}

#[test]
fn new_theme_refuses_a_file() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("theme");
    fs::write(&file, "x").unwrap();
    let err = new_theme(&file, None).unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().contains("is not a folder"), "{err}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "x");
}

#[test]
fn a_folder_name_that_is_not_a_theme_name_needs_name() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("My Blog");
    let err = new_theme(&dir, None).unwrap_err();
    assert!(matches!(err, NewError::Name { .. }), "{err:?}");
    assert_eq!(err.exit_code(), 2);
    let message = err.to_string();
    assert!(message.contains("My Blog"), "{message}");
    assert!(
        message.contains("1-40 lowercase letters, digits or '-'"),
        "{message}"
    );
    assert!(message.contains("--name"), "{message}");
    assert!(!dir.exists(), "nothing is created");
}

#[test]
fn an_invalid_name_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("ok");
    let err = new_theme(&dir, Some("Bad_Name")).unwrap_err();
    assert!(matches!(err, NewError::Name { .. }), "{err:?}");
    assert!(err.to_string().contains("lowercase"), "{err}");
    assert!(!dir.exists());
}

#[test]
fn the_builtin_name_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    for (dir, name) in [
        (tmp.path().join("mine"), Some("default")),
        (tmp.path().join("default"), None),
    ] {
        let err = new_theme(&dir, name).unwrap_err();
        assert!(matches!(err, NewError::Reserved), "{err:?}");
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("default"), "{err}");
        assert!(!dir.exists());
    }
}

#[cfg(unix)]
#[test]
fn new_theme_refuses_a_symbolic_link() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let err = new_theme(&link, None).unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().contains("is a symbolic link"), "{err}");
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
}

#[test]
fn accent_borders_stay_visible_in_dark_mode() {
    // The default accent equals the dark page colour, so nothing may draw
    // with var(--accent) directly: rules use --rule (and links --link),
    // which the dark scheme redefines.
    let css = fs::read_to_string(starter_dir().join("assets/style.css")).unwrap();
    let uses: Vec<&str> = css
        .lines()
        .filter(|line| line.contains("var(--accent)"))
        .map(str::trim)
        .collect();
    assert_eq!(
        uses,
        [
            "--link: var(--accent);",
            "--rule: var(--accent);",
            "--link: color-mix(in srgb, var(--accent) 30%, #f2f3f5);",
        ]
    );
    let dark = &css[css.find("prefers-color-scheme: dark").unwrap()..];
    let dark = &dark[..dark.find("\n}\n").unwrap()];
    assert!(dark.contains("--rule: var(--link);"), "{dark}");
    assert!(dark.contains("--link: color-mix("), "{dark}");
    for rule in [
        "6px solid var(--rule)",
        "4px solid var(--rule)",
        "3px solid var(--rule)",
        "border-left-color: var(--rule)",
    ] {
        assert!(css.contains(rule), "missing {rule}");
    }
}
