//! `fpost-theme dev`: a local preview of a theme folder. Every sample page of the
//! check is served at the path it stands for, with the public site's
//! headers, and the theme reloads when its files change.
//!
//! - **Sample data only.** No database and no `DATA_DIR`: the pages are
//!   exactly what `check` renders, and nothing is ever written.
//! - **Reload by polling.** Before a request, when the last look is older
//!   than [`DevOptions::poll`], the folder's fingerprint (path, size and
//!   modification time of every file) is taken again; on a change the
//!   theme is checked again with [`check_path`], the same function as
//!   `fpost-theme check`. Walks and checks run in `spawn_blocking`.
//! - **Errors in the browser.** While the theme does not load, every theme
//!   page answers `500` with a kit-built page naming the file and line.
//! - **Host check.** Only `localhost`, `127.0.0.1`, `[::1]` (any port) or
//!   the bound address are answered, against DNS rebinding; any other
//!   `Host` gets `421`.
//! - **Assets from memory.** `/assets/…` is served only from the loaded
//!   theme ([`Theme::asset`]), never from the disk by path.

mod pages;

use std::fmt;
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use axum::Router;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use fp_theme::csp::{ASSET_CSP, PUBLIC_CSP, SANDBOX_CSP, extend_csp};
use fp_theme::folder::fingerprint;
use fp_theme::report::{Finding, Input, Report, Stats, check_path};
use fp_theme::{
    MAX_TEXT_CHARS, OptionKind, SAMPLE_COVER_640_URL, SAMPLE_COVER_URL, SiteLanguage, Theme,
    ThemeLoadError,
};
use tokio::sync::Mutex;

use pages::Problem;
pub use pages::escape_html;

/// Where the HTML post's frame points in the preview.
const FRAME_BASE: &str = "/_kit/pages";

/// The policy of the kit's own error page.
const ERROR_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";

/// The policy of the kit page (it has a form).
const KIT_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'";

/// The placeholder site logo (160 × 32) and icon (180 × 180).
const LOGO_PNG: &[u8] = include_bytes!("../../assets/logo.png");
const ICON_PNG: &[u8] = include_bytes!("../../assets/icon.png");

/// The sample cover (1200 × 675) and its 640 px variant, at the paths the
/// samples name ([`SAMPLE_COVER_URL`], [`SAMPLE_COVER_640_URL`]).
const COVER_JPG: &[u8] = include_bytes!("../../assets/cover.jpg");
const COVER_640_WEBP: &[u8] = include_bytes!("../../assets/cover-640.webp");

/// How `fpost-theme dev` runs.
#[derive(Debug, Clone)]
pub struct DevOptions {
    /// The theme folder.
    pub dir: PathBuf,
    /// The site language at start (`--lang`).
    pub language: SiteLanguage,
    /// The folder is looked at again at most this often (250 ms; zero in
    /// tests).
    pub poll: Duration,
    /// The address the server listens on (for the banner and the host
    /// check).
    pub bound: SocketAddr,
}

/// What `fpost-theme dev` prints first: `Serving <name> <version> at
/// http://<addr>/`, or `Serving <dir> at …` when the theme does not load,
/// then that error.
#[derive(Debug, Clone)]
pub struct Banner {
    line: String,
    error: Option<String>,
}

impl Banner {
    /// The one-line error when the theme did not load at start.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

impl fmt::Display for Banner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.line)
    }
}

/// The settings of the preview, kept in memory only.
#[derive(Debug, Clone)]
pub struct Settings {
    pub language: SiteLanguage,
    /// Whether the sample site has a logo and an icon.
    pub branding: bool,
    /// Option values; resolved against the theme before each render.
    pub options: serde_json::Value,
}

impl Settings {
    /// `en, branding on, options: flag=true`.
    fn describe(&self, theme: Option<&Theme>) -> String {
        let mut text = format!(
            "{}, branding {}",
            self.language.code(),
            if self.branding { "on" } else { "off" }
        );
        if let Some(theme) = theme
            && !theme.options().is_empty()
        {
            let values = theme.resolve_options(&self.options);
            let list: Vec<String> = theme
                .options()
                .iter()
                .map(|d| format!("{}={}", d.key, value_text(&values[&d.key])))
                .collect();
            text.push_str(", options: ");
            text.push_str(&list.join(", "));
        }
        text
    }
}

/// A theme that loaded, with its files (for source excerpts of render
/// errors) and what the walk skipped.
struct Loaded {
    theme: Theme,
    files: Vec<(String, Bytes)>,
    skipped: Vec<String>,
}

type Fingerprint = Result<Vec<(String, u64, SystemTime)>, String>;
type Loading = Result<Arc<Loaded>, Arc<Report>>;

struct Dev {
    fingerprint: Fingerprint,
    last_look: Instant,
    loaded: Loading,
    settings: Settings,
    terminal: Terminal,
}

#[derive(Clone)]
struct Shared {
    dev: Arc<Mutex<Dev>>,
    dir: Arc<PathBuf>,
    poll: Duration,
    bound: SocketAddr,
}

/// The preview's router and the line to print first. It checks the theme
/// once, synchronously (walk, pack, every sample render): call it before
/// the runtime starts, or from blocking code; `fpost-theme dev` does the former.
pub fn router(opts: DevOptions) -> (Router, Banner) {
    let print = take_fingerprint(&opts.dir);
    let loaded = load(&opts.dir);
    let addr = format!("http://{}/", opts.bound);
    let banner = match &loaded {
        Ok(loaded) => Banner {
            line: format!(
                "Serving {} {} at {addr}",
                loaded.theme.name(),
                loaded.theme.version()
            ),
            error: None,
        },
        Err(report) => Banner {
            line: format!("Serving {} at {addr}", opts.dir.display()),
            error: Some(report_problem(report).one_line()),
        },
    };
    let options = match &loaded {
        Ok(loaded) => loaded.theme.resolve_options(&serde_json::Value::Null),
        Err(_) => serde_json::Value::Null,
    };
    let shared = Shared {
        dev: Arc::new(Mutex::new(Dev {
            fingerprint: print,
            last_look: Instant::now(),
            loaded,
            terminal: Terminal::default(),
            settings: Settings {
                language: opts.language,
                branding: true,
                options,
            },
        })),
        dir: Arc::new(opts.dir),
        poll: opts.poll,
        bound: opts.bound,
    };
    let app = Router::new()
        .route("/assets/{theme}/{hash}/{*path}", get(asset))
        .route("/site/{file}", get(site_image))
        .route("/media/{*path}", get(media_image))
        .route("/_kit", get(kit))
        .route("/_kit/set", get(kit_set))
        .route("/_kit/pages/{*path}", get(frame))
        .fallback(theme_page)
        // Outermost: a foreign host reaches nothing, not even the reload.
        .layer(middleware::from_fn_with_state(shared.clone(), host_check))
        .with_state(shared);
    (app, banner)
}

/// `line` on stdout; a closed stdout is ignored (the server keeps going).
/// The terminal lines of the server: a line equal to the last one is not
/// printed again (the error page refreshes every 2 seconds), unless it
/// comes from a reload.
#[derive(Debug, Default)]
struct Terminal {
    last: Option<String>,
}

impl Terminal {
    /// Print `line` unless it repeats the last one and is not `fresh`;
    /// whether it was printed.
    fn say(&mut self, line: String, fresh: bool) -> bool {
        if !fresh && self.last.as_deref() == Some(line.as_str()) {
            return false;
        }
        say(&line);
        self.last = Some(line);
        true
    }
}

pub fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    // A closed stdout (a pipe) must not stop the dev server.
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

fn take_fingerprint(dir: &FsPath) -> Fingerprint {
    fingerprint(dir).map_err(|err| err.to_string())
}

/// Check the folder as `fpost-theme check` does; a theme that passes is loaded.
fn load(dir: &FsPath) -> Loading {
    let label = dir.display().to_string();
    match check_path(&Input::Folder(dir.to_path_buf()), &label) {
        Ok(mut report) => match report.checked.take() {
            Some(checked) if report.error.is_none() => Ok(Arc::new(Loaded {
                theme: checked.theme,
                files: checked.files,
                skipped: std::mem::take(&mut report.skipped),
            })),
            _ => {
                report.zip = None;
                Err(Arc::new(report))
            }
        },
        Err(err) => Err(Arc::new(unreadable(label, err.to_string()))),
    }
}

/// A report for a folder that cannot be read.
fn unreadable(label: String, message: String) -> Report {
    Report {
        input: label,
        kind: "folder",
        theme: None,
        stats: Stats::default(),
        error: Some(Finding {
            code: "unreadable",
            path: None,
            line: None,
            message,
            sample: None,
            excerpt: None,
        }),
        warnings: Vec::new(),
        skipped: Vec::new(),
        checked: None,
        zip: None,
    }
}

fn report_problem(report: &Report) -> Problem {
    let finding = report.error.as_ref();
    Problem {
        location: pages::location(
            finding.and_then(|f| f.path.as_deref()),
            finding.and_then(|f| f.line),
        ),
        message: finding.map_or_else(
            || "the theme was refused".to_string(),
            |f| f.message.clone(),
        ),
        sample: finding.and_then(|f| f.sample.clone()),
        settings: None,
        line: finding.and_then(|f| f.line),
        excerpt: finding.and_then(|f| f.excerpt.clone()).unwrap_or_default(),
        skipped: report.skipped.clone(),
    }
}

fn render_problem(err: &ThemeLoadError, loaded: &Loaded, settings: String) -> Problem {
    let excerpt = match (&err.path, err.line) {
        (Some(path), Some(line)) => loaded
            .files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, bytes)| pages::excerpt(bytes, line))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    Problem {
        location: pages::location(err.path.as_deref(), err.line),
        message: err.message.clone(),
        sample: err.sample.clone(),
        settings: Some(settings),
        line: err.line,
        excerpt,
        skipped: loaded.skipped.clone(),
    }
}

impl Shared {
    /// The theme and settings to answer with, after looking at the folder
    /// again when the last look is older than the poll interval.
    async fn current(&self) -> (Loading, Settings) {
        let mut dev = self.dev.lock().await;
        if dev.last_look.elapsed() >= self.poll {
            let dir = Arc::clone(&self.dir);
            let print = tokio::task::spawn_blocking(move || take_fingerprint(&dir))
                .await
                .unwrap_or_else(|err| Err(err.to_string()));
            dev.last_look = Instant::now();
            if print != dev.fingerprint {
                dev.fingerprint = print;
                let dir = Arc::clone(&self.dir);
                let started = Instant::now();
                let loaded = tokio::task::spawn_blocking(move || load(&dir))
                    .await
                    .unwrap_or_else(|err| {
                        Err(Arc::new(unreadable(
                            self.dir.display().to_string(),
                            err.to_string(),
                        )))
                    });
                match &loaded {
                    Ok(new) => {
                        dev.terminal.say(
                            format!(
                                "reloaded {} {} ({} ms)",
                                new.theme.name(),
                                new.theme.version(),
                                started.elapsed().as_millis()
                            ),
                            true,
                        );
                        // Options the theme no longer declares are dropped.
                        dev.settings.options = new.theme.resolve_options(&dev.settings.options);
                    }
                    Err(report) => {
                        dev.terminal.say(report_problem(report).one_line(), true);
                    }
                }
                dev.loaded = loaded;
            }
        }
        (dev.loaded.clone(), dev.settings.clone())
    }
}

// ---------------------------------------------------------------- host check

async fn host_check(State(shared): State<Shared>, request: Request, next: Next) -> Response {
    // One `Host` header of visible ASCII; with none (HTTP/2), the URI's
    // authority. Two headers, or one that is not text, are refused.
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(host), None) => host.to_str().ok().map(str::to_string),
        (None, _) => request.uri().authority().map(|a| a.as_str().to_string()),
        (Some(_), Some(_)) => None,
    };
    if host.is_some_and(|host| allowed_host(&host, shared.bound)) {
        return next.run(request).await;
    }
    (
        StatusCode::MISDIRECTED_REQUEST,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        format!(
            "421 Misdirected Request: fpost-theme dev answers only to localhost, 127.0.0.1, [::1] or {}\n",
            shared.bound
        ),
    )
        .into_response()
}

/// `localhost`, `127.0.0.1` or `[::1]` with any port, or the bound
/// address itself (a missing port is 80).
fn allowed_host(host: &str, bound: SocketAddr) -> bool {
    let host = host.to_ascii_lowercase();
    let (name, port) = if host.starts_with('[') {
        let Some(end) = host.find(']') else {
            return false;
        };
        let (name, rest) = host.split_at(end + 1);
        match rest {
            "" => (name, None),
            _ => match rest.strip_prefix(':') {
                Some(port) => (name, Some(port)),
                None => return false,
            },
        }
    } else {
        match host.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host.as_str(), None),
        }
    };
    let port = match port {
        None => None,
        // Digits only: `u16::from_str` would take `+1`.
        Some(port) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            match port.parse::<u16>() {
                Ok(port) => Some(port),
                Err(_) => return false,
            }
        }
        Some(_) => return false,
    };
    if matches!(name, "localhost" | "127.0.0.1" | "[::1]") {
        return true;
    }
    let bound_name = match bound.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    name == bound_name && port.unwrap_or(80) == bound.port()
}

// ---------------------------------------------------------------- theme pages

/// The sample page a path stands for, and whether it is the 404.
fn sample_for(path: &str, query: Option<&str>) -> &'static str {
    let segments: Vec<&str> = path.strip_prefix('/').unwrap_or(path).split('/').collect();
    match segments.as_slice() {
        [""] => "home",
        ["posts"] | ["page", _] => "page-2",
        ["posts", "kitchen-sink"] => "post-all-blocks",
        ["posts", "trang-html" | "bai-viet-3"] => "post-html",
        ["posts", slug] if !slug.is_empty() => "post",
        ["preview", rest @ ..] if rest.first().is_some_and(|s| !s.is_empty()) => "post-preview",
        ["tags"] => "tags",
        ["tags", slug] | ["tags", slug, "page", _] if !slug.is_empty() => "tag",
        ["search"] => {
            let has_query = query
                .unwrap_or_default()
                .split('&')
                .any(|pair| pair.strip_prefix("q=").is_some_and(|q| !q.is_empty()));
            if has_query { "search" } else { "search-empty" }
        }
        _ => "not-found",
    }
}

async fn theme_page(State(shared): State<Shared>, method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
            "",
        )
            .into_response();
    }
    let id = sample_for(uri.path(), uri.query());
    let status = if id == "not-found" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::OK
    };
    let (loaded, settings) = shared.current().await;
    let loaded = match loaded {
        Ok(loaded) => loaded,
        Err(report) => return error_response(&report_problem(&report)),
    };
    let options = loaded.theme.resolve_options(&settings.options);
    match loaded.theme.render_sample(
        id,
        settings.language,
        settings.branding,
        &options,
        FRAME_BASE,
    ) {
        Ok(html) => {
            let csp = if id == "post-html" {
                extend_csp(PUBLIC_CSP, "'self'", None)
            } else {
                PUBLIC_CSP.to_string()
            };
            page_response(status, &csp, html)
        }
        Err(err) => {
            let problem = render_problem(&err, &loaded, settings.describe(Some(&loaded.theme)));
            shared
                .dev
                .lock()
                .await
                .terminal
                .say(problem.one_line(), false);
            error_response(&problem)
        }
    }
}

fn page_response(status: StatusCode, csp: &str, html: String) -> Response {
    let mut response = (status, html).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(csp) = HeaderValue::from_str(csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    response
}

fn error_response(problem: &Problem) -> Response {
    page_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        ERROR_CSP,
        pages::error_page(problem),
    )
}

// ---------------------------------------------------------------- assets

/// `/assets/{theme}/{hash}/{*path}`: the loaded theme's file, from memory,
/// only when the hash is its current one.
async fn asset(
    State(shared): State<Shared>,
    Path((theme, hash, path)): Path<(String, String, String)>,
) -> Response {
    let (loaded, _) = shared.current().await;
    let found = loaded.ok().and_then(|loaded| {
        (loaded.theme.name() == theme)
            .then(|| loaded.theme.asset(&hash, &path))
            .flatten()
            .map(|a| (a.content_type, a.bytes.clone()))
    });
    match found {
        Some((content_type, bytes)) => asset_response(content_type, bytes),
        None => not_found(),
    }
}

/// `/site/logo-{x}.png` and `/site/icon-{x}.png`: the placeholders the
/// sample site's logo and icon point at.
async fn site_image(Path(file): Path<String>) -> Response {
    let named = |prefix: &str| {
        file.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(".png"))
            .is_some_and(|x| !x.is_empty())
    };
    if named("logo-") {
        asset_response("image/png", Bytes::from_static(LOGO_PNG))
    } else if named("icon-") {
        asset_response("image/png", Bytes::from_static(ICON_PNG))
    } else {
        not_found()
    }
}

/// `/media/…`: the sample cover and its variant; nothing else.
async fn media_image(uri: Uri) -> Response {
    match uri.path() {
        path if path == SAMPLE_COVER_URL => {
            asset_response("image/jpeg", Bytes::from_static(COVER_JPG))
        }
        path if path == SAMPLE_COVER_640_URL => {
            asset_response("image/webp", Bytes::from_static(COVER_640_WEBP))
        }
        _ => not_found(),
    }
}

fn asset_response(content_type: &'static str, bytes: Bytes) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_SECURITY_POLICY, ASSET_CSP),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            // A hash can come back while an author edits back and forth.
            (header::CACHE_CONTROL, "no-cache"),
        ],
        bytes,
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        "not found\n",
    )
        .into_response()
}

// ---------------------------------------------------------------- kit pages

async fn kit(State(shared): State<Shared>) -> Response {
    let (loaded, settings) = shared.current().await;
    kit_response(StatusCode::OK, &loaded, &settings, None)
}

fn kit_response(
    status: StatusCode,
    loaded: &Loading,
    settings: &Settings,
    notice: Option<&str>,
) -> Response {
    let problem;
    let theme = match loaded {
        Ok(loaded) => Ok(&loaded.theme),
        Err(report) => {
            problem = report_problem(report);
            Err(&problem)
        }
    };
    page_response(status, KIT_CSP, pages::kit_page(theme, settings, notice))
}

/// `/_kit/set`: change the language, the branding and option values (all
/// or nothing), then `303` to `/_kit`; a bad value gets a `400` kit page
/// naming the field.
async fn kit_set(
    State(shared): State<Shared>,
    Query(fields): Query<Vec<(String, String)>>,
) -> Response {
    let (loaded, settings) = shared.current().await;
    let theme = loaded.as_ref().ok().map(|l| &l.theme);
    match apply(theme, &settings, &fields) {
        Ok(next) => {
            shared.dev.lock().await.settings = next;
            (StatusCode::SEE_OTHER, [(header::LOCATION, "/_kit")]).into_response()
        }
        Err(notice) => kit_response(StatusCode::BAD_REQUEST, &loaded, &settings, Some(&notice)),
    }
}

/// `true`/`on`/`1` or `false`/`off`/`0`.
fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" | "on" | "1" => Some(true),
        "false" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn value_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The settings after the form `fields`: `lang`, `branding` and
/// `opt.<key>`. Options not in the form keep their value. Option values
/// are checked by [`Theme::validate_options`], the admin's own check.
fn apply(
    theme: Option<&Theme>,
    current: &Settings,
    fields: &[(String, String)],
) -> Result<Settings, String> {
    let mut next = current.clone();
    let mut changed: Vec<(&str, &str)> = Vec::new();
    for (name, value) in fields {
        match name.as_str() {
            "lang" => {
                next.language = SiteLanguage::from_code(value)
                    .ok_or_else(|| format!("lang: {value:?} is not a site language (en or vi)"))?;
            }
            "branding" => {
                next.branding = parse_bool(value)
                    .ok_or_else(|| format!("branding: expects on or off, not {value:?}"))?;
            }
            _ => {
                if let Some(key) = name.strip_prefix("opt.") {
                    changed.push((key, value));
                }
                // Other fields are not settings and are ignored.
            }
        }
    }
    if changed.is_empty() {
        return Ok(next);
    }
    let Some(theme) = theme else {
        return Err("the theme did not load, so its options cannot be set".to_string());
    };
    let values = theme.resolve_options(&current.options);
    let mut form: Vec<(String, String)> = theme
        .options()
        .iter()
        .map(|d| (d.key.clone(), value_text(&values[&d.key])))
        .collect();
    for (key, value) in changed {
        let Some(decl) = theme.options().iter().find(|d| d.key == key) else {
            return Err(format!("option {key:?}: the theme declares no such option"));
        };
        let value = if decl.kind == OptionKind::Boolean {
            // The admin's form is a checkbox (any value is on); here a
            // typo must not silently mean `true`.
            match parse_bool(value) {
                Some(on) => on.to_string(),
                None => {
                    return Err(format!(
                        "option {key:?}: expects true or false, not {value:?}"
                    ));
                }
            }
        } else {
            value.to_string()
        };
        if let Some(slot) = form.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
        }
    }
    next.options = theme.validate_options(&form).map_err(|(key, code)| {
        let why = match code {
            "theme_option_color" => "expects a colour like #15171c".to_string(),
            "theme_option_choice" => "is not one of its choices".to_string(),
            _ => format!("expects one line of at most {MAX_TEXT_CHARS} characters"),
        };
        format!("option {key:?}: {why}")
    })?;
    Ok(next)
}

/// `/_kit/pages/{*path}`: the placeholder in the HTML post's frame.
async fn frame() -> Response {
    page_response(StatusCode::OK, SANDBOX_CSP, pages::frame_page())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terminal_skips_exact_repeats_unless_fresh() {
        let mut terminal = Terminal::default();
        assert!(terminal.say("error: a".into(), false));
        assert!(!terminal.say("error: a".into(), false));
        assert!(terminal.say("error: b".into(), false));
        assert!(terminal.say("error: b".into(), true));
        assert!(!terminal.say("error: b".into(), false));
        assert!(terminal.say("reloaded x 1.0.0 (1 ms)".into(), true));
        assert!(terminal.say("error: b".into(), false));
    }

    #[test]
    fn hosts() {
        let bound: SocketAddr = "127.0.0.1:4000".parse().unwrap();
        for host in [
            "localhost",
            "localhost:1",
            "127.0.0.1:4000",
            "[::1]",
            "[::1]:80",
            "LocalHost",
        ] {
            assert!(allowed_host(host, bound), "{host}");
        }
        for host in [
            "",
            "evil.example",
            "localhost:",
            "localhost:x",
            "localhost:+1",
            "localhost:99999",
            "[::1",
            "[::1]x",
            "127.0.0.2",
            "::1",
            "localhost.:4000",
        ] {
            assert!(!allowed_host(host, bound), "{host}");
        }
        let v6: SocketAddr = "[fe80::1]:4000".parse().unwrap();
        assert!(allowed_host("[fe80::1]:4000", v6));
        assert!(!allowed_host("[fe80::1]:4001", v6));
        let any: SocketAddr = "0.0.0.0:4000".parse().unwrap();
        assert!(allowed_host("localhost:4000", any));
        assert!(!allowed_host("192.168.1.2:4000", any));
    }

    #[test]
    fn paths_map_onto_samples() {
        for (path, query, id) in [
            ("/", None, "home"),
            ("/posts", None, "page-2"),
            ("/page/3", None, "page-2"),
            ("/posts/kitchen-sink", None, "post-all-blocks"),
            ("/posts/trang-html", None, "post-html"),
            ("/posts/bai-viet-3", None, "post-html"),
            ("/posts/x", None, "post"),
            ("/posts/", None, "not-found"),
            ("/preview/42", None, "post-preview"),
            ("/preview/a/b", None, "post-preview"),
            ("/preview/", None, "not-found"),
            ("/tags", None, "tags"),
            ("/tags/x", None, "tag"),
            ("/tags/x/page/2", None, "tag"),
            ("/tags/x/page", None, "not-found"),
            ("/search", None, "search-empty"),
            ("/search", Some("q="), "search-empty"),
            ("/search", Some("a=1&q=ha+noi"), "search"),
            ("/feed.xml", None, "not-found"),
            ("/page", None, "not-found"),
        ] {
            assert_eq!(sample_for(path, query), id, "{path} {query:?}");
        }
    }
}
