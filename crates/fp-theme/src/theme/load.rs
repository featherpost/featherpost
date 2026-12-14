//! Loading a theme from its files, with the checks every theme passes: the
//! allowed layout, no scripts, a valid manifest, both catalogs, every
//! contract template, templates that compile. The built-in theme passes the
//! same checks as an uploaded one; only the reserved name differs.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use minijinja::value::Kwargs;
use minijinja::{Environment, Error, ErrorKind, State, UndefinedBehavior, Value};
use serde::Deserialize;

#[cfg(any(test, feature = "builtin"))]
use super::builtin::BUILTIN;
use super::filters::{date_filter, iso_filter};
use super::options::{self, OptionDecl};
use super::render::{FUEL_PER_RENDER, Theme, ThemeAsset};
use super::strings::Catalogs;
use super::{CONTRACT_TEMPLATES, CONTRACT_VERSION};

/// The name of the built-in theme, reserved: no uploaded theme may use it.
pub const BUILTIN_NAME: &str = "default";

/// Longest theme name, in characters.
const MAX_NAME_CHARS: usize = 40;

/// Where a theme comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeSource {
    /// Embedded in the binary; named [`BUILTIN_NAME`].
    Builtin,
    /// Uploaded from the admin; may not use [`BUILTIN_NAME`].
    Uploaded,
}

/// Why a theme was refused: the file at fault and the line, when known, a
/// message for the admin and the sample render that failed, if any (shown
/// as `path: line N: message [sample: …]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeLoadError {
    /// Path inside the theme, e.g. `templates/post.html`.
    pub path: Option<String>,
    /// 1-based line in `path`.
    pub line: Option<u32>,
    pub message: String,
    /// The sample render that failed: `<label>, <lang>[, options: …]`.
    pub sample: Option<String>,
}

impl ThemeLoadError {
    /// An error about the theme as a whole.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            path: None,
            line: None,
            message: message.into(),
            sample: None,
        }
    }

    /// An error about the file at `path`.
    pub fn at(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: Some(path.into()),
            ..Self::new(message)
        }
    }

    /// An error about line `line` of the file at `path`.
    pub(super) fn at_line(
        path: impl Into<String>,
        line: Option<u32>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            line,
            ..Self::at(path, message)
        }
    }

    /// A TOML error in the file at `path` (source `src`), with the line of
    /// the parser's span when it has one. A missing field of the top table
    /// is reported over the whole document (`0..len`) or, by `toml` 1.x, as
    /// the empty span `0..0`: neither points at a line, so there is none.
    pub(super) fn toml(path: &str, src: &str, err: &toml::de::Error) -> Self {
        let line = err
            .span()
            .filter(|span| span.start != 0 || (span.end != 0 && span.end != src.len()))
            .map(|span| line_of(src, span.start.min(src.len())));
        Self::at_line(path, line, err.message())
    }
}

impl std::fmt::Display for ThemeLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(path) = &self.path {
            write!(f, "{path}: ")?;
        }
        if let Some(line) = self.line {
            write!(f, "line {line}: ")?;
        }
        f.write_str(&self.message)?;
        if let Some(sample) = &self.sample {
            write!(f, " [sample: {sample}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for ThemeLoadError {}

/// A minijinja compile or render error as a [`ThemeLoadError`]: the
/// template minijinja names (else `fallback`), the line and the cause. An
/// error raised inside an included template arrives wrapped in the
/// including one's; the innermost named error is the one reported.
pub(super) fn jinja_error(err: &Error, fallback: &str) -> ThemeLoadError {
    let mut innermost = err;
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        if let Some(inner) = cause.downcast_ref::<Error>()
            && inner.name().is_some()
        {
            innermost = inner;
        }
        source = cause.source();
    }
    let err = innermost;
    let path = err
        .name()
        .map(|name| format!("templates/{name}"))
        .unwrap_or_else(|| fallback.to_string());
    let mut message = match err.detail() {
        Some(detail) => format!("{}: {detail}", err.kind()),
        None => err.kind().to_string(),
    };
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        message.push_str(&format!(" ({cause})"));
        source = cause.source();
    }
    let line = err.line().and_then(|line| u32::try_from(line).ok());
    ThemeLoadError::at_line(path, line, message)
}

/// `theme.toml` as written. Unknown top-level keys are ignored, so later
/// contract additions do not break older builds' parsing; `[[options]]`
/// entries are checked strictly by [`options::parse`].
#[derive(Deserialize)]
struct RawManifest {
    name: String,
    version: String,
    featherpost: String,
    license: String,
    options: Option<toml::Value>,
}

/// A checked `theme.toml`.
struct Manifest {
    name: String,
    version: String,
    options: Vec<OptionDecl>,
}

/// What a theme file is, by its path.
enum Kind {
    Manifest,
    Locale(&'static str),
    /// A template, by its name below `templates/`.
    Template(String),
    /// A static file: path below `assets/` and content type.
    Asset(String, &'static str),
    /// Top-level `README*` and `LICENSE*`: accepted, not loaded.
    Ignored,
}

/// Sort a theme file by its path, or say why it is not allowed.
fn classify(path: &str) -> Result<Kind, String> {
    if path.to_ascii_lowercase().ends_with(".js") {
        return Err("JavaScript files are not allowed in a theme".into());
    }
    let valid = !path.is_empty()
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."));
    if !valid {
        return Err("not a valid path".into());
    }
    if path == "theme.toml" {
        return Ok(Kind::Manifest);
    }
    if let Some(lang) = path.strip_prefix("locales/") {
        return match lang {
            "en.toml" => Ok(Kind::Locale("en")),
            "vi.toml" => Ok(Kind::Locale("vi")),
            _ => Err("only locales/en.toml and locales/vi.toml are allowed".into()),
        };
    }
    if let Some(name) = path.strip_prefix("templates/") {
        let stem = name
            .rsplit('/')
            .next()
            .and_then(|f| f.strip_suffix(".html"));
        return match stem {
            Some(stem) if !stem.is_empty() => Ok(Kind::Template(name.to_string())),
            _ => Err("only .html files are allowed under templates/".into()),
        };
    }
    if let Some(asset) = path.strip_prefix("assets/") {
        // `asset_url()` returns the path unescaped, so keep it URL-safe.
        if !asset
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        {
            return Err("asset paths may only use letters, digits, `.`, `_`, `-` and `/`".into());
        }
        return match content_type(asset) {
            Some(ty) => Ok(Kind::Asset(asset.to_string(), ty)),
            None => Err(
                "file type not allowed under assets/ (css, woff2, svg, png, jpg, webp, txt)".into(),
            ),
        };
    }
    if !path.contains('/') && (path.starts_with("README") || path.starts_with("LICENSE")) {
        return Ok(Kind::Ignored);
    }
    Err("file not allowed in a theme".into())
}

/// Content type of a theme asset by extension; `None` for anything else.
fn content_type(path: &str) -> Option<&'static str> {
    let (stem, ext) = path.rsplit_once('.')?;
    if stem.is_empty() || stem.ends_with('/') {
        return None;
    }
    Some(match ext {
        "css" => "text/css; charset=utf-8",
        "woff2" => "font/woff2",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "webp" => "image/webp",
        "txt" => "text/plain; charset=utf-8",
        _ => return None,
    })
}

/// The 1-based line of byte offset `at` in `src`.
fn line_of(src: &str, at: usize) -> u32 {
    let lines = src.as_bytes()[..at].iter().filter(|&&b| b == b'\n').count();
    u32::try_from(lines + 1).unwrap_or(u32::MAX)
}

/// Find an event-handler attribute such as `onclick=` in template source;
/// returns its line and name.
///
/// The rule, deliberately simple and free of regexes: inside a tag (after a
/// `<` and before the next `>`), a whitespace, `/`, `"` or `'` byte followed
/// by `on` (any ASCII case), one or more ASCII letters, optional ASCII
/// whitespace and `=`. It does not parse HTML or the template language, so
/// odd templates can trip it (a `<` in text opens a "tag" until the next
/// `>`); a normal `onclick="…"`, `ONLOAD = x` or `"x"onerror=y` is always
/// caught.
pub(super) fn event_handler(src: &str) -> Option<(u32, &str)> {
    let b = src.as_bytes();
    let mut in_tag = false;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'<' => in_tag = true,
            b'>' => in_tag = false,
            c if in_tag && (c.is_ascii_whitespace() || matches!(c, b'/' | b'"' | b'\'')) => {
                let start = i + 1;
                let Some(head) = b.get(start..start + 2) else {
                    continue;
                };
                if !head.eq_ignore_ascii_case(b"on") {
                    continue;
                }
                let mut end = start + 2;
                while b.get(end).is_some_and(u8::is_ascii_alphabetic) {
                    end += 1;
                }
                if end == start + 2 {
                    continue;
                }
                let mut eq = end;
                while b.get(eq).is_some_and(u8::is_ascii_whitespace) {
                    eq += 1;
                }
                if b.get(eq) == Some(&b'=') {
                    return Some((line_of(src, start), &src[start..end]));
                }
            }
            _ => {}
        }
    }
    None
}

/// Refuse template source that could run a script: a `<script` element
/// (ASCII case ignored) or an event-handler attribute ([`event_handler`]).
/// The error carries the line and the reason.
fn check_template_source(src: &str) -> Result<(), (u32, String)> {
    if let Some(at) = src.to_ascii_lowercase().find("<script") {
        return Err((
            line_of(src, at),
            "<script> is not allowed; themes may not run scripts".into(),
        ));
    }
    if let Some((line, name)) = event_handler(src) {
        return Err((
            line,
            format!(
                "the event-handler attribute {name}= is not allowed; themes may not run scripts"
            ),
        ));
    }
    Ok(())
}

/// `true` for 1 to [`MAX_NAME_CHARS`] lowercase ASCII letters, digits or `-`.
pub fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `true` for `MAJOR.MINOR.PATCH`, ASCII digits only, no leading zeros.
pub fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (*p == "0" || !p.starts_with('0'))
        })
}

fn utf8(path: &str, bytes: &Bytes) -> Result<String, ThemeLoadError> {
    std::str::from_utf8(bytes)
        .map(str::to_string)
        .map_err(|_| ThemeLoadError::at(path, "not UTF-8 text"))
}

fn parse_manifest(src: &str, source: ThemeSource) -> Result<Manifest, ThemeLoadError> {
    let err = |message: String| ThemeLoadError::at("theme.toml", message);
    let manifest: RawManifest =
        toml::from_str(src).map_err(|e| ThemeLoadError::toml("theme.toml", src, &e))?;
    if manifest.license.trim().is_empty() {
        return Err(err("license is empty".into()));
    }
    if !valid_name(&manifest.name) {
        return Err(err(format!(
            "name {:?} must be 1 to {MAX_NAME_CHARS} lowercase letters, digits or '-'",
            manifest.name
        )));
    }
    if source == ThemeSource::Uploaded && manifest.name == BUILTIN_NAME {
        return Err(err(format!(
            "the name {BUILTIN_NAME:?} is reserved for the built-in theme"
        )));
    }
    if !valid_version(&manifest.version) {
        return Err(err(format!(
            "version {:?} must be MAJOR.MINOR.PATCH, digits only (for example 1.0.0)",
            manifest.version
        )));
    }
    if manifest.featherpost != CONTRACT_VERSION {
        return Err(err(format!(
            "featherpost = {:?}: this build supports theme contract {CONTRACT_VERSION:?}",
            manifest.featherpost
        )));
    }
    let options = match manifest.options {
        None => Vec::new(),
        Some(toml::Value::Array(list)) => options::parse(list)?,
        Some(_) => return Err(err("options must be a list of [[options]] tables".into())),
    };
    Ok(Manifest {
        name: manifest.name,
        version: manifest.version,
        options,
    })
}

/// Name, version and number of options of the `theme.toml` among
/// `files`, when it parses and passes the manifest checks of an upload;
/// `None` otherwise. For a report on a theme refused after its manifest.
pub(crate) fn manifest_summary(files: &[(String, Bytes)]) -> Option<(String, String, usize)> {
    let (_, bytes) = files.iter().find(|(path, _)| path == "theme.toml")?;
    let src = std::str::from_utf8(bytes).ok()?;
    let manifest = parse_manifest(src, ThemeSource::Uploaded).ok()?;
    Some((manifest.name, manifest.version, manifest.options.len()))
}

/// The built-in theme's files, borrowed from the binary (no copy).
#[cfg(any(test, feature = "builtin"))]
pub(super) fn builtin_entries() -> Vec<(String, Bytes)> {
    BUILTIN
        .iter()
        .map(|&(path, bytes)| (path.to_string(), Bytes::from_static(bytes)))
        .collect()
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

/// Hash every asset and point stylesheet `url("...")` references at the
/// hashed URLs (other files first, so a stylesheet's own hash covers the
/// URLs it contains). Bytes are shared, not copied, except stylesheets.
fn load_assets(
    theme: &str,
    files: Vec<(String, &'static str, Bytes)>,
) -> Result<Vec<ThemeAsset>, ThemeLoadError> {
    let mut assets = Vec::new();
    let mut stylesheets = Vec::new();
    for (path, content_type, bytes) in files {
        if path.ends_with(".css") {
            stylesheets.push((path, content_type, bytes));
        } else {
            assets.push(ThemeAsset::new(path, content_type, bytes));
        }
    }
    for (path, content_type, bytes) in stylesheets {
        let css = utf8(&format!("assets/{path}"), &bytes)?;
        let css = rewrite_css_urls(&css, theme, &assets);
        assets.push(ThemeAsset::new(
            path,
            content_type,
            Bytes::from(css.into_bytes()),
        ));
    }
    Ok(assets)
}

/// Point every `url(...)` in `css` that names a theme asset at the asset's
/// hashed URL. Quoted with `"` or `'`, or not quoted at all; `data:`,
/// `http(s):`, `//` and `#` references and unknown paths stay as written.
fn rewrite_css_urls(css: &str, theme: &str, assets: &[ThemeAsset]) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("url(") {
        let (before, after) = rest.split_at(start + "url(".len());
        out.push_str(before);
        let Some(close) = after.find(')') else {
            rest = after;
            break;
        };
        let inner = after[..close].trim();
        let target = inner
            .strip_prefix('"')
            .and_then(|i| i.strip_suffix('"'))
            .or_else(|| inner.strip_prefix('\'').and_then(|i| i.strip_suffix('\'')))
            .unwrap_or(inner);
        let external = ["data:", "http:", "https:", "//", "#"]
            .iter()
            .any(|prefix| target.to_ascii_lowercase().starts_with(prefix));
        match assets.iter().find(|a| !external && a.path == target) {
            Some(asset) => out.push_str(&format!(
                "\"/assets/{theme}/{}/{}\"",
                asset.hash8, asset.path
            )),
            None => out.push_str(&after[..close]),
        }
        rest = &after[close..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn error_display_names_the_path() {
        let err = ThemeLoadError::at("templates/post.html", "unknown variable");
        assert_eq!(err.to_string(), "templates/post.html: unknown variable");
        let err = ThemeLoadError::new("no theme.toml");
        assert_eq!(err.to_string(), "no theme.toml");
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
    fn versions_have_no_leading_zeros() {
        for good in ["0.0.0", "1.0.0", "10.20.30", "0.1.0"] {
            assert!(valid_version(good), "{good}");
        }
        for bad in [
            "01.0.0", "1.00.0", "1.0.01", "00.0.0", "1.0", "1.0.0.0", "a.b.c", "1..0", "",
        ] {
            assert!(!valid_version(bad), "{bad}");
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
    fn event_handler_rule() {
        for bad in [
            "<a onclick=x>",
            "<a ONCLICK = x>",
            "<a\tonload\n=x>",
            "<a b=\"c\" onfocus='x'>",
        ] {
            assert!(event_handler(bad).is_some(), "{bad}");
        }
        for good in [
            "<p>Click on= here, online=yes</p>",
            "<a data-on=\"x\" aria-label=\"turn on\">",
            "<a href=\"/on\">on</a>",
            "<a class=\"button\">",
            "<a on=x>",
            "<a once>",
            "on click = x",
        ] {
            assert!(event_handler(good).is_none(), "{good}");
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
    fn display_puts_line_and_sample_around_the_message() {
        let err = ThemeLoadError {
            path: Some("templates/a.html".into()),
            line: Some(7),
            message: "boom".into(),
            sample: Some("tag page, vi".into()),
        };
        assert_eq!(
            err.to_string(),
            "templates/a.html: line 7: boom [sample: tag page, vi]"
        );
        let err = ThemeLoadError {
            path: None,
            line: Some(2),
            message: "boom".into(),
            sample: None,
        };
        assert_eq!(err.to_string(), "line 2: boom");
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

    fn asset(path: &str, hash8: &str) -> ThemeAsset {
        ThemeAsset {
            path: path.to_string(),
            content_type: "font/woff2",
            bytes: Bytes::new(),
            hash8: hash8.to_string(),
        }
    }

    #[test]
    fn css_urls_are_rewritten_in_every_quoting_form() {
        let assets = [asset("fonts/a.woff2", "11111111")];
        let hashed = r#"url("/assets/t/11111111/fonts/a.woff2")"#;
        for src in [
            r#"url("fonts/a.woff2")"#,
            "url('fonts/a.woff2')",
            "url(fonts/a.woff2)",
            "url( fonts/a.woff2 )",
        ] {
            let css = format!("a {{ src: {src} format(\"woff2\"); }}");
            assert_eq!(
                rewrite_css_urls(&css, "t", &assets),
                format!("a {{ src: {hashed} format(\"woff2\"); }}"),
                "{src}"
            );
        }
    }

    #[test]
    fn css_urls_that_are_not_theme_assets_stay() {
        let assets = [asset("fonts/a.woff2", "11111111")];
        let css = r##"a { b: url(data:image/png;base64,AAAA) url("https://x.example/a.woff2")
            url('//x.example/a') url(#frag) url(HTTP://x.example/a) url(fonts/missing.woff2) url(unclosed"##;
        assert_eq!(rewrite_css_urls(css, "t", &assets), css);
    }
}
