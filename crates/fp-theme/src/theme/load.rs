//! Loading a theme from its files, with the checks every theme passes: the
//! allowed layout, no scripts, a valid manifest, both catalogs, every
//! contract template, templates that compile. The built-in theme passes the
//! same checks as an uploaded one; only the reserved name differs.
//!
//! The error is in `error`, the manifest in `manifest`, the allowed files
//! and the no-script rule in `layout`, the hashed assets in `assets`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use minijinja::value::Kwargs;
use minijinja::{Environment, Error, ErrorKind, State, UndefinedBehavior, Value};

use super::CONTRACT_TEMPLATES;
use super::assets::load_assets;
#[cfg(any(test, feature = "builtin"))]
use super::builtin::builtin_entries;
use super::error::{ThemeLoadError, jinja_error};
use super::filters::{date_filter, iso_filter};
use super::layout::{Kind, check_template_source, classify};
use super::manifest::parse_manifest;
use super::render::{FUEL_PER_RENDER, Theme};
use super::strings::Catalogs;

/// The name of the built-in theme, reserved: no uploaded theme may use it.
pub const BUILTIN_NAME: &str = "default";

/// Where a theme comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeSource {
    /// Embedded in the binary; named [`BUILTIN_NAME`].
    Builtin,
    /// Uploaded from the admin; may not use [`BUILTIN_NAME`].
    Uploaded,
}

pub(super) fn utf8(path: &str, bytes: &Bytes) -> Result<String, ThemeLoadError> {
    std::str::from_utf8(bytes)
        .map(str::to_string)
        .map_err(|_| ThemeLoadError::at(path, "not UTF-8 text"))
}

/// Every file below `root`, by `/`-separated path relative to it. Symbolic
/// links and special files are refused, naming them.
fn read_dir_files(root: &Path) -> Result<Vec<(String, Bytes)>, ThemeLoadError> {
    let io = |what: &str, err: std::io::Error| {
        ThemeLoadError::new(format!("cannot read theme {what}: {err}"))
    };
    let mut files = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let shown = if prefix.is_empty() {
            "directory"
        } else {
            prefix.as_str()
        };
        for entry in std::fs::read_dir(&dir).map_err(|e| io(shown, e))? {
            let entry = entry.map_err(|e| io(shown, e))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(ThemeLoadError::at(
                    format!("{prefix}{}", name.to_string_lossy()),
                    "file name is not UTF-8",
                ));
            };
            let rel = format!("{prefix}{name}");
            let kind = entry.file_type().map_err(|e| io(&rel, e))?;
            if kind.is_symlink() {
                return Err(ThemeLoadError::at(rel, "symbolic links are not allowed"));
            } else if kind.is_dir() {
                stack.push((entry.path(), format!("{rel}/")));
            } else if kind.is_file() {
                let bytes = std::fs::read(entry.path()).map_err(|e| io(&rel, e))?;
                files.push((rel, Bytes::from(bytes)));
            } else {
                return Err(ThemeLoadError::at(rel, "not a regular file"));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

impl Theme {
    /// Load the embedded default theme. A failure is a programming error.
    /// Only with the `builtin` feature.
    #[cfg(any(test, feature = "builtin"))]
    pub fn load_builtin() -> Result<Theme, ThemeLoadError> {
        Self::from_entries(builtin_entries(), ThemeSource::Builtin)
    }

    /// Load an uploaded theme from the directory it was installed in. The
    /// files may have changed on disk since the upload, so every check runs
    /// again.
    pub fn load_dir(dir: &Path) -> Result<Theme, ThemeLoadError> {
        Self::from_entries(read_dir_files(dir)?, ThemeSource::Uploaded)
    }

    /// Load and check a theme from its files (paths relative to the theme
    /// root, `/`-separated).
    pub fn from_entries(
        files: Vec<(String, Bytes)>,
        source: ThemeSource,
    ) -> Result<Theme, ThemeLoadError> {
        let mut seen = HashSet::new();
        // A path that is also a folder of another path cannot be written.
        let mut folders = HashSet::new();
        for (path, _) in &files {
            for (at, _) in path.match_indices('/') {
                folders.insert(path[..at].to_string());
            }
        }
        if let Some((path, _)) = files.iter().find(|(path, _)| folders.contains(path)) {
            return Err(ThemeLoadError::at(
                path,
                "is a file and also a folder of another path",
            ));
        }
        let mut manifest = None;
        let mut locales: HashMap<&'static str, String> = HashMap::new();
        let mut templates = Vec::new();
        let mut assets = Vec::new();
        for (path, bytes) in files {
            if !seen.insert(path.clone()) {
                return Err(ThemeLoadError::at(path, "appears twice"));
            }
            match classify(&path).map_err(|message| ThemeLoadError::at(&path, message))? {
                Kind::Manifest => manifest = Some(utf8(&path, &bytes)?),
                Kind::Locale(lang) => {
                    locales.insert(lang, utf8(&path, &bytes)?);
                }
                Kind::Template(name) => {
                    let src = utf8(&path, &bytes)?;
                    check_template_source(&src).map_err(|(line, message)| {
                        ThemeLoadError::at_line(&path, Some(line), message)
                    })?;
                    templates.push((name, src));
                }
                Kind::Asset(path, content_type) => assets.push((path, content_type, bytes)),
                Kind::Ignored => {}
            }
        }

        let manifest = manifest.ok_or_else(|| ThemeLoadError::at("theme.toml", "missing"))?;
        let manifest = parse_manifest(&manifest, source)?;
        let mut locale = |lang: &str| {
            let path = format!("locales/{lang}.toml");
            locales
                .remove(lang)
                .ok_or_else(|| ThemeLoadError::at(path, "missing"))
        };
        let (en, vi) = (locale("en")?, locale("vi")?);
        let catalogs = Arc::new(Catalogs::parse(&en, &vi)?);

        for name in CONTRACT_TEMPLATES {
            if !templates.iter().any(|(n, _)| n == name) {
                return Err(ThemeLoadError::at(
                    format!("templates/{name}"),
                    "missing; every theme needs it",
                ));
            }
        }

        let assets = load_assets(&manifest.name, assets)?;
        let urls: HashMap<String, String> = assets
            .iter()
            .map(|a| {
                let url = format!("/assets/{}/{}/{}", manifest.name, a.hash8, a.path);
                (a.path.clone(), url)
            })
            .collect();

        let mut env = Environment::new();
        // Any undefined variable is a bug in the theme and must fail.
        env.set_undefined_behavior(UndefinedBehavior::Strict);
        env.set_fuel(Some(FUEL_PER_RENDER));
        for (name, src) in templates {
            let path = format!("templates/{name}");
            env.add_template_owned(name, src)
                .map_err(|err| jinja_error(&err, &path))?;
        }
        let strings = catalogs.clone();
        env.add_function("t", move |state: &State, key: &str, args: Kwargs| {
            strings.t(state, key, args)
        });
        env.add_function("asset_url", move |path: &str| -> Result<Value, Error> {
            urls.get(path)
                // Built from the theme name, a hex hash and a known asset path.
                .map(|url| Value::from_safe_string(url.clone()))
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidOperation,
                        format!("unknown theme asset {path:?}"),
                    )
                })
        });
        env.add_filter("date", date_filter);
        env.add_filter("iso", iso_filter);

        Ok(Theme {
            name: manifest.name,
            version: manifest.version,
            source,
            env,
            assets,
            options: manifest.options,
            catalogs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::builtin::BUILTIN;

    const MANIFEST: &str =
        "name = \"paper\"\nversion = \"1.2.3\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n";

    /// The built-in theme's files with `path` set to `content` (added when
    /// it is not there).
    fn with(files: Vec<(String, Bytes)>, path: &str, content: &str) -> Vec<(String, Bytes)> {
        let mut files: Vec<_> = files.into_iter().filter(|(p, _)| p != path).collect();
        files.push((path.to_string(), Bytes::from(content.to_string())));
        files
    }

    /// The built-in theme renamed `paper`, so it can be loaded as uploaded.
    fn uploaded() -> Vec<(String, Bytes)> {
        with(builtin_entries(), "theme.toml", MANIFEST)
    }

    fn load_err(files: Vec<(String, Bytes)>) -> ThemeLoadError {
        Theme::from_entries(files, ThemeSource::Uploaded).unwrap_err()
    }

    #[test]
    fn builtin_theme_passes_the_upload_checks() {
        let builtin = Theme::load_builtin().unwrap();
        assert_eq!(builtin.key(), "default");
        assert_eq!(builtin.version(), "1.1.0");
        assert!(!builtin.has_screenshot());

        let theme = Theme::from_entries(uploaded(), ThemeSource::Uploaded).unwrap();
        assert_eq!(theme.name(), "paper");
        assert_eq!(theme.version(), "1.2.3");
        assert_eq!(theme.key(), "paper@1.2.3");
    }

    #[test]
    fn missing_contract_template_is_named() {
        let files = uploaded()
            .into_iter()
            .filter(|(p, _)| p != "templates/tag.html")
            .collect();
        let err = load_err(files);
        assert_eq!(err.path.as_deref(), Some("templates/tag.html"), "{err}");
    }

    #[test]
    fn missing_manifest_or_locale_is_refused() {
        for path in ["theme.toml", "locales/vi.toml"] {
            let files = uploaded().into_iter().filter(|(p, _)| p != path).collect();
            let err = load_err(files);
            assert_eq!(err.path.as_deref(), Some(path), "{err}");
        }
    }

    #[test]
    fn javascript_is_refused_anywhere() {
        for path in [
            "assets/app.js",
            "assets/x/app.JS",
            "templates/a.js",
            "app.js",
        ] {
            let err = load_err(with(uploaded(), path, "alert(1)"));
            assert_eq!(err.path.as_deref(), Some(path), "{err}");
        }
    }

    #[test]
    fn files_outside_the_layout_are_refused() {
        for path in [
            "notes.md",
            "assets/run.sh",
            "assets/page.html",
            "templates/style.css",
            "locales/fr.toml",
            "templates/.html",
            "templates//x.html",
            "assets/../theme.toml",
            "docs/README.md",
        ] {
            let err = load_err(with(uploaded(), path, "x"));
            assert_eq!(err.path.as_deref(), Some(path), "{err}");
        }
    }

    #[test]
    fn asset_paths_use_a_safe_character_set() {
        for path in [
            "assets/a b.css",
            "assets/a\"b.css",
            "assets/a'b.css",
            "assets/a<b>.css",
            "assets/a%20b.css",
            "assets/a?b.css",
            "assets/a#b.css",
            "assets/\u{e9}.css",
        ] {
            let err = load_err(with(uploaded(), path, "x"));
            assert_eq!(err.path.as_deref(), Some(path), "{err}");
        }
        Theme::from_entries(
            with(uploaded(), "assets/fonts/a-b_c.1.css", "x"),
            ThemeSource::Uploaded,
        )
        .unwrap();
    }

    #[test]
    fn a_file_cannot_also_be_a_folder() {
        for order in [false, true] {
            let mut files = with(uploaded(), "assets/x.css", "a");
            files = with(files, "assets/x.css/y.png", "b");
            if order {
                files.reverse();
            }
            let err = load_err(files);
            assert_eq!(err.path.as_deref(), Some("assets/x.css"), "{err}");
        }
    }

    #[test]
    fn readme_and_license_are_accepted_but_not_loaded() {
        let files = with(with(uploaded(), "README.md", "# Paper"), "LICENSE", "MIT");
        let theme = Theme::from_entries(files, ThemeSource::Uploaded).unwrap();
        assert!(theme.env.get_template("README.md").is_err());
        assert!(theme.assets.iter().all(|a| !a.path.contains("README")));
    }

    #[test]
    fn script_element_in_a_template_is_refused() {
        for src in ["<script>alert(1)</script>", "<SCRIPT src=x>", "<ScRiPt\n>"] {
            let template =
                format!("{{% extends \"base.html\" %}}{{% block content %}}{src}{{% endblock %}}");
            let err = load_err(with(uploaded(), "templates/404.html", &template));
            assert_eq!(err.path.as_deref(), Some("templates/404.html"), "{src}");
            assert!(err.message.contains("script"), "{err}");
        }
    }

    #[test]
    fn event_handler_attribute_in_a_template_is_refused() {
        for src in [
            r#"<a href="/" onclick="x()">"#,
            "<body ONLOAD = 'x'>",
            "<a\nonmouseover=x>",
            "<img src=x/onerror=y>",
            r#"<a href="x"onclick="y">"#,
            "<a{% if a %} onclick=\"y\"{% endif %}>",
        ] {
            let template =
                format!("{{% extends \"base.html\" %}}{{% block content %}}{src}{{% endblock %}}");
            let err = load_err(with(uploaded(), "templates/404.html", &template));
            assert_eq!(err.path.as_deref(), Some("templates/404.html"), "{src}");
        }
    }

    #[test]
    fn reserved_and_bad_names_are_refused() {
        let manifest = |name: &str| {
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n"
            )
        };
        let err = load_err(with(uploaded(), "theme.toml", &manifest("default")));
        assert_eq!(err.path.as_deref(), Some("theme.toml"));
        assert!(err.message.contains("default"), "{err}");
        let long = "a".repeat(41);
        for name in ["", "My Theme", "a_b", "Paper", long.as_str()] {
            let err = load_err(with(uploaded(), "theme.toml", &manifest(name)));
            assert_eq!(err.path.as_deref(), Some("theme.toml"), "{name}: {err}");
        }
        let ok = "a".repeat(40);
        assert!(
            Theme::from_entries(
                with(uploaded(), "theme.toml", &manifest(&ok)),
                ThemeSource::Uploaded
            )
            .is_ok()
        );
    }

    #[test]
    fn bad_versions_are_refused() {
        for version in [
            "1.0",
            "1.0.0-beta",
            "v1.0.0",
            "1..0",
            "1.0.0.0",
            "",
            "1.a.0",
        ] {
            let manifest = format!(
                "name = \"paper\"\nversion = \"{version}\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n"
            );
            let err = load_err(with(uploaded(), "theme.toml", &manifest));
            assert_eq!(err.path.as_deref(), Some("theme.toml"), "{version}: {err}");
        }
    }

    #[test]
    fn unknown_manifest_keys_are_ignored() {
        let manifest = format!("{MANIFEST}homepage = \"https://example.com\"\n[extra]\nx = 1\n");
        assert!(
            Theme::from_entries(
                with(uploaded(), "theme.toml", &manifest),
                ThemeSource::Uploaded
            )
            .is_ok()
        );
    }

    #[test]
    fn compile_error_names_template_and_line() {
        let err = load_err(with(
            uploaded(),
            "templates/post.html",
            "{% extends \"base.html\" %}\n{% block content %}\n{% if %}\n{% endblock %}",
        ));
        assert_eq!(err.path.as_deref(), Some("templates/post.html"), "{err}");
        assert_eq!(err.line, Some(3), "{err}");
    }

    #[test]
    fn a_jinja_error_keeps_its_display_and_carries_the_line() {
        let err = load_err(with(uploaded(), "templates/post.html", "{% if %}"));
        assert!(
            err.to_string()
                .starts_with("templates/post.html: line 1: syntax error"),
            "{err}"
        );
        assert_eq!(err.line, Some(1), "{err}");
        assert!(err.message.starts_with("syntax error"), "{err:?}");
        assert!(!err.message.contains("line"), "{err:?}");
        assert_eq!(err.sample, None);
    }

    #[test]
    fn a_script_carries_its_line() {
        let template = "{% extends \"base.html\" %}\n{% block content %}\n<p><script>x</script>\n{% endblock %}";
        let err = load_err(with(uploaded(), "templates/404.html", template));
        assert_eq!(err.line, Some(3), "{err}");
        assert_eq!(
            err.to_string(),
            "templates/404.html: line 3: <script> is not allowed; themes may not run scripts"
        );
        let template =
            "{% extends \"base.html\" %}{% block content %}\n<a onclick=\"x\">{% endblock %}";
        let err = load_err(with(uploaded(), "templates/404.html", template));
        assert_eq!(err.line, Some(2), "{err}");
        assert!(err.message.starts_with("the event-handler"), "{err:?}");
    }

    #[test]
    fn a_toml_syntax_error_carries_its_line() {
        let manifest = format!("{MANIFEST}oops = = 1\n");
        let err = load_err(with(uploaded(), "theme.toml", &manifest));
        assert_eq!(err.path.as_deref(), Some("theme.toml"), "{err}");
        assert_eq!(err.line, Some(5), "{err}");
        let manifest = "name = \"paper\"\nversion = \"1.2.3\"\nfeatherpost = \"1\"\nlicense = [\n";
        let err = load_err(with(uploaded(), "theme.toml", manifest));
        assert_eq!(err.line, Some(4), "{err}");
        assert!(err.to_string().starts_with("theme.toml: line 4: "), "{err}");

        let vi = include_str!("../../../../themes/default/locales/vi.toml");
        let mut lines: Vec<&str> = vi.lines().collect();
        lines[3] = "broken = \"no end";
        let err = load_err(with(uploaded(), "locales/vi.toml", &lines.join("\n")));
        assert_eq!(err.path.as_deref(), Some("locales/vi.toml"), "{err}");
        assert_eq!(err.line, Some(4), "{err}");
    }

    #[test]
    fn a_toml_missing_field_has_no_line() {
        // The parser's span covers the whole document: there is no line to
        // point at, so the admin sees the message alone, as before M10.
        let manifest = "name = \"paper\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n";
        let err = load_err(with(uploaded(), "theme.toml", manifest));
        assert_eq!(err.path.as_deref(), Some("theme.toml"), "{err}");
        assert_eq!(err.line, None, "{err}");
        assert_eq!(err.to_string(), "theme.toml: missing field `version`");
    }

    #[test]
    fn jpg_webp_and_screenshot_assets() {
        let files = with(
            with(uploaded(), "assets/a.jpg", "jpg"),
            "assets/b.webp",
            "webp",
        );
        let files = with(files, "assets/screenshot.png", "png");
        let theme = Theme::from_entries(files, ThemeSource::Uploaded).unwrap();
        let ty = |path: &str| {
            theme
                .assets
                .iter()
                .find(|a| a.path == path)
                .unwrap()
                .content_type
        };
        assert_eq!(ty("a.jpg"), "image/jpeg");
        assert_eq!(ty("b.webp"), "image/webp");
        assert!(theme.has_screenshot());
    }

    #[test]
    fn builtin_assets_are_not_copied() {
        let theme = Theme::load_builtin().unwrap();
        let asset = theme.assets.iter().find(|a| a.path == "logo.svg").unwrap();
        let embedded = BUILTIN
            .iter()
            .find(|(p, _)| p.strip_prefix("assets/") == Some(asset.path.as_str()))
            .unwrap()
            .1;
        assert_eq!(asset.bytes.as_ptr(), embedded.as_ptr());
    }

    fn write_dir(files: &[(String, Bytes)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, bytes) in files {
            let target = dir.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, bytes).unwrap();
        }
        dir
    }

    #[test]
    fn load_dir_reads_every_file_and_checks_it() {
        let dir = write_dir(&uploaded());
        let theme = Theme::load_dir(dir.path()).unwrap();
        assert_eq!(theme.key(), "paper@1.2.3");
        assert!(theme.assets.iter().any(|a| a.path == "style.css"));

        std::fs::write(dir.path().join("assets/evil.js"), "x").unwrap();
        let err = Theme::load_dir(dir.path()).unwrap_err();
        assert_eq!(err.path.as_deref(), Some("assets/evil.js"), "{err}");
        std::fs::remove_file(dir.path().join("assets/evil.js")).unwrap();

        std::fs::write(
            dir.path().join("templates/404.html"),
            "{% extends \"base.html\" %}{% block content %}<a onclick=\"x\">{% endblock %}",
        )
        .unwrap();
        let err = Theme::load_dir(dir.path()).unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/404.html"), "{err}");
    }

    #[test]
    fn load_dir_refuses_names_from_another_theme() {
        let dir = write_dir(&with(
            uploaded(),
            "theme.toml",
            "name = \"default\"\nversion = \"1.0.0\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n",
        ));
        let err = Theme::load_dir(dir.path()).unwrap_err();
        assert_eq!(err.path.as_deref(), Some("theme.toml"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn load_dir_refuses_symlinks() {
        let dir = write_dir(&uploaded());
        std::os::unix::fs::symlink("/etc/hosts", dir.path().join("assets/hosts.txt")).unwrap();
        let err = Theme::load_dir(dir.path()).unwrap_err();
        assert_eq!(err.path.as_deref(), Some("assets/hosts.txt"), "{err}");
    }

    #[test]
    fn load_dir_of_a_missing_directory_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Theme::load_dir(&dir.path().join("nope")).is_err());
    }
}
