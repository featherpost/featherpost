//! The dev server itself: its options and banner, the router, the shared
//! state behind it, the terminal lines, and the host check against DNS
//! rebinding.

use std::fmt;
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use fp_theme::SiteLanguage;
use fp_theme::color_scheme::COLOR_SCHEME_PATH;
use tokio::sync::Mutex;

use super::kit::{Settings, choose_scheme, kit, kit_set};
use super::reload::{Fingerprint, Loading, load, report_problem, take_fingerprint};
use super::serve::{asset, frame, media_image, site_image, theme_page};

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

pub(super) struct Dev {
    pub(super) fingerprint: Fingerprint,
    pub(super) last_look: Instant,
    pub(super) loaded: Loading,
    pub(super) settings: Settings,
    pub(super) terminal: Terminal,
}

#[derive(Clone)]
pub(super) struct Shared {
    pub(super) dev: Arc<Mutex<Dev>>,
    pub(super) dir: Arc<PathBuf>,
    pub(super) poll: Duration,
    pub(super) bound: SocketAddr,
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
                scheme: None,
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
        .route(COLOR_SCHEME_PATH, post(choose_scheme))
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
pub(super) struct Terminal {
    last: Option<String>,
}

impl Terminal {
    /// Print `line` unless it repeats the last one and is not `fresh`;
    /// whether it was printed.
    pub(super) fn say(&mut self, line: String, fresh: bool) -> bool {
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
}
