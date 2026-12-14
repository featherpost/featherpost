//! The heartbeat ("dead man's switch"): every few minutes the server tells
//! a monitor such as Healthchecks.io that it is alive. When the beats stop
//! (the machine, the container or the job loop died), the monitor alerts
//! the owner. A beat goes to the URL itself while [`health::check`]
//! passes, and to `<url>/fail` with the reason (`database` or `disk`)
//! while it does not, so a broken disk is reported at once instead of
//! after the monitor's grace time.
//!
//! Each beat is one `POST` with a plain-text body, tried once: no retry,
//! no redirect followed, the reply is not read. Nothing about the blog is
//! sent. The URL is a secret (anyone holding it can keep the check green)
//! and never reaches a log line.

use std::path::PathBuf;
use std::time::Duration;

use crate::db::Db;
use crate::services::health::{self, Problem};
use crate::services::senders::{BoxFuture, redact};

/// How long one beat may take, connection included: well under the
/// shortest interval, so beats never pile up.
const TIMEOUT: Duration = Duration::from_secs(10);

/// What sends a beat. The server uses [`HttpPinger`]; tests use a fake.
pub trait Pinger: Send + Sync {
    /// `POST` `body` to `url`; `Err` says why no `2xx` came back.
    fn ping<'a>(&'a self, url: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// The real [`Pinger`]: the shared TLS setup, one limit for the whole
/// call, no redirect.
pub struct HttpPinger {
    agent: ureq::Agent,
}

impl HttpPinger {
    /// A pinger with its own HTTP client.
    pub fn new() -> Self {
        let agent = ureq::Agent::config_builder()
            .tls_config(crate::services::http_client::tls())
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .user_agent(concat!("featherpost/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self { agent }
    }
}

impl Default for HttpPinger {
    fn default() -> Self {
        Self::new()
    }
}

impl Pinger for HttpPinger {
    fn ping<'a>(&'a self, url: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let agent = self.agent.clone();
            let (url, body) = (url.to_string(), body.to_string());
            let call = tokio::task::spawn_blocking(move || post(&agent, &url, &body));
            // The agent's own limit ends the call; this one only guards
            // against a blocking thread that never returns.
            match tokio::time::timeout(TIMEOUT + Duration::from_secs(1), call).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err("the request stopped unexpectedly".to_string()),
                Err(_) => Err(format!("timed out after {} s", TIMEOUT.as_secs())),
            }
        })
    }
}

/// What one beat found, and whether the monitor heard it.
pub(crate) struct BeatReport {
    /// What [`health::check`] found.
    pub(crate) health: Result<(), Problem>,
    /// `Err` with why the monitor was not told, the URL removed.
    pub(crate) delivered: Result<(), String>,
}

/// One beat: run [`health::check`] and tell the monitor at `url`.
pub(crate) async fn beat(db: &Db, tmp_dir: PathBuf, url: &str, pinger: &dyn Pinger) -> BeatReport {
    let health = health::check(db, tmp_dir).await;
    let (target, body) = signal(url, health);
    let delivered = pinger
        .ping(&target, body)
        .await
        .map_err(|err| hide_url(&err, url));
    BeatReport { health, delivered }
}

/// Where a beat goes and what it says: the URL and `ok` while healthy,
/// `<url>/fail` and the reason otherwise (the Healthchecks.io convention,
/// also understood by other monitors).
fn signal(url: &str, health: Result<(), Problem>) -> (String, &'static str) {
    match health {
        Ok(()) => (url.to_string(), "ok"),
        Err(problem) => (
            format!("{}/fail", url.trim_end_matches('/')),
            problem.as_str(),
        ),
    }
}

/// `POST` on a blocking thread; any status other than `2xx` is an error.
fn post(agent: &ureq::Agent, url: &str, body: &str) -> Result<(), String> {
    let response = agent
        .post(url)
        .header("Content-Type", "text/plain; charset=utf-8")
        .send(body.as_bytes())
        .map_err(|err| err.to_string())?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("HTTP {status}"))
    }
}

/// `err` without the URL or its path: the path is the check's secret.
fn hide_url(err: &str, url: &str) -> String {
    let path = url::Url::parse(url)
        .map(|parsed| parsed.path().trim_matches('/').to_string())
        .unwrap_or_default();
    redact(err, &[url, url.trim_end_matches('/'), &path])
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// A one-request HTTP server on a loopback port: answers `reply` and
    /// hands back the request line and body it got.
    fn serve_once(reply: &'static str) -> (String, std::thread::JoinHandle<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            stream.write_all(reply.as_bytes()).unwrap();
            (
                request_line.trim().to_string(),
                String::from_utf8(body).unwrap(),
            )
        });
        (address, server)
    }

    const OK: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nOK";

    #[test]
    fn a_problem_goes_to_the_fail_address() {
        let url = "https://hc-ping.com/5f2c";
        assert_eq!(signal(url, Ok(())), (url.to_string(), "ok"));
        assert_eq!(
            signal(url, Err(Problem::Disk)),
            ("https://hc-ping.com/5f2c/fail".to_string(), "disk")
        );
        assert_eq!(
            signal("https://hc-ping.com/5f2c/", Err(Problem::Database)),
            ("https://hc-ping.com/5f2c/fail".to_string(), "database")
        );
    }

    #[test]
    fn errors_never_show_the_url() {
        let url = "https://hc-ping.com/5f2c-secret";
        let err = "https://hc-ping.com/5f2c-secret/fail: Connection refused; path 5f2c-secret";
        let hidden = hide_url(err, url);
        assert!(!hidden.contains("5f2c-secret"), "{hidden}");
        assert!(hidden.contains("Connection refused"), "{hidden}");
    }

    #[tokio::test]
    async fn the_pinger_posts_the_body() {
        let (address, server) = serve_once(OK);
        let url = format!("{address}/ping/abc");
        HttpPinger::new().ping(&url, "ok").await.unwrap();
        let (request_line, body) = server.join().unwrap();
        assert_eq!(request_line, "POST /ping/abc HTTP/1.1");
        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn a_refusal_or_a_redirect_is_an_error() {
        let (address, _server) =
            serve_once("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        let err = HttpPinger::new().ping(&address, "ok").await.unwrap_err();
        assert_eq!(err, "HTTP 404");
        let (address, _server) = serve_once(
            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: 0\r\n\
             connection: close\r\n\r\n",
        );
        let err = HttpPinger::new().ping(&address, "ok").await.unwrap_err();
        assert_eq!(err, "HTTP 302");
    }

    #[tokio::test]
    async fn a_beat_reports_both_health_and_delivery() {
        let (dir, db) = crate::db::test_db().await;
        let (address, server) = serve_once(OK);
        let report = beat(&db, dir.path().join("tmp"), &address, &HttpPinger::new()).await;
        assert_eq!(report.health, Ok(()));
        assert_eq!(report.delivered, Ok(()));
        assert_eq!(server.join().unwrap().1, "ok");
    }
}
