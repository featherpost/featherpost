//! Sending notifications outside the admin: email over SMTP (lettre,
//! rustls) and Telegram over HTTPS (ureq, rustls). Configured by the
//! environment only (`SMTP_URL`, `SMTP_FROM`, `TELEGRAM_BOT_TOKEN`).
//! The same HTTPS client asks GitHub for the latest release (the optional
//! update check).
//!
//! Every send gives up after [`SEND_TIMEOUT`], and every error text passes
//! through [`redact`], so the SMTP password and the bot token never reach
//! a log line, the database or a page.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use lettre::message::Mailbox;
use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

use crate::config::{Config, SmtpSecurity, SmtpUrl};
use crate::services::updates::{RELEASES_URL, Release};

/// How long one send may take.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(20);

/// The Telegram Bot API.
const TELEGRAM_API: &str = "https://api.telegram.org";

/// A boxed future that may move between threads.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What sends notifications outside the admin. The application uses
/// [`RealSenders`]; tests put a fake in its place.
pub trait Senders: Send + Sync {
    /// `SMTP_URL` and `SMTP_FROM` are set.
    fn email_configured(&self) -> bool;
    /// `TELEGRAM_BOT_TOKEN` is set.
    fn telegram_configured(&self) -> bool;
    /// One plain-text message to every address in `to` (all in `To`).
    fn send_email<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
    /// [`Senders::send_email`] with a fixed `Message-ID` (`local@domain`,
    /// without the angle brackets): a message sent twice (a retry after a
    /// send whose result was lost) is then one message for mail clients
    /// that merge copies. A sender that cannot set it sends as usual.
    fn send_email_with_id<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
        message_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        let _ = message_id; // Only the real sender sets it.
        self.send_email(to, subject, body)
    }
    /// One plain-text message to a chat, in a topic when `thread` is set.
    fn send_telegram<'a>(
        &'a self,
        chat: &'a str,
        thread: Option<&'a str>,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
    /// The latest release on GitHub ([`RELEASES_URL`]); no cookies, no
    /// data about the blog.
    fn latest_release(&self) -> BoxFuture<'_, Result<Release, String>>;
}

/// `err` with every non-empty secret replaced by `***`.
pub fn redact(err: &str, secrets: &[&str]) -> String {
    let mut secrets: Vec<&str> = secrets.iter().copied().filter(|s| !s.is_empty()).collect();
    // Longer first, so a secret holding another is removed whole.
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = err.to_string();
    for secret in secrets {
        out = out.replace(secret, "***");
    }
    out
}

struct Email {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

/// The senders configured by the environment.
pub struct RealSenders {
    email: Option<Email>,
    /// Bot token, if set.
    telegram: Option<String>,
    agent: ureq::Agent,
    /// Everything [`redact`] removes from error texts.
    secrets: Vec<String>,
}

impl RealSenders {
    /// Build the senders from the configuration (validated at start).
    pub fn new(cfg: &Config) -> anyhow::Result<Self> {
        let mut secrets = Vec::new();
        let email = match (&cfg.smtp_url, &cfg.smtp_from) {
            (Some(url), Some(from)) => {
                let url = std::str::from_utf8(url.expose())
                    .ok()
                    .and_then(|url| SmtpUrl::parse(url).ok())
                    .ok_or_else(|| anyhow::anyhow!("invalid SMTP_URL"))?;
                let from: Mailbox = from
                    .parse()
                    .map_err(|_| anyhow::anyhow!("invalid SMTP_FROM"))?;
                secrets.extend(url.secrets());
                Some(Email {
                    transport: transport(&url)?,
                    from,
                })
            }
            _ => None,
        };
        let telegram = cfg
            .telegram_bot_token
            .as_ref()
            .map(|token| String::from_utf8_lossy(token.expose()).into_owned());
        if let Some(token) = &telegram {
            secrets.push(token.clone());
            secrets.push(token.replace(':', "%3A"));
        }
        // ring, the provider lettre uses too; the roots are webpki's. ring
        // has no post-quantum key exchange (hence the deprecation); the
        // alternative, aws-lc-rs, needs a C build and a larger binary.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(std::sync::Arc::new(provider))
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(SEND_TIMEOUT))
            .http_status_as_error(false)
            .user_agent(concat!("featherpost/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Ok(Self {
            email,
            telegram,
            agent,
            secrets,
        })
    }

    fn redact(&self, err: &str) -> String {
        let secrets: Vec<&str> = self.secrets.iter().map(String::as_str).collect();
        redact(err, &secrets)
    }
}

/// The SMTP transport of a parsed `SMTP_URL`: `smtps` is TLS from the
/// first byte, `smtp` must upgrade with STARTTLS.
fn transport(url: &SmtpUrl) -> anyhow::Result<AsyncSmtpTransport<Tokio1Executor>> {
    let builder = match url.security {
        SmtpSecurity::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&url.host),
        SmtpSecurity::StartTls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&url.host),
    }
    .map_err(|_| anyhow::anyhow!("invalid SMTP_URL: cannot set up TLS for its host"))?;
    let mut builder = builder.timeout(Some(SEND_TIMEOUT));
    if let Some(port) = url.port {
        builder = builder.port(port);
    }
    if let Some(user) = &url.user {
        let password = url.password.clone().unwrap_or_default();
        builder = builder.credentials(Credentials::new(user.clone(), password));
    }
    Ok(builder.build())
}

impl Senders for RealSenders {
    fn email_configured(&self) -> bool {
        self.email.is_some()
    }

    fn telegram_configured(&self) -> bool {
        self.telegram.is_some()
    }

    fn send_email<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.email_message(to, subject, body, None)
    }

    fn send_email_with_id<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
        message_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.email_message(to, subject, body, Some(message_id))
    }

    fn send_telegram<'a>(
        &'a self,
        chat: &'a str,
        thread: Option<&'a str>,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.telegram_message(chat, thread, text)
    }

    fn latest_release(&self) -> BoxFuture<'_, Result<Release, String>> {
        self.release()
    }
}

impl RealSenders {
    /// Build and send one plain-text email, with `message_id` when given.
    fn email_message<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
        message_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(email) = &self.email else {
                return Err("email is not configured (SMTP_URL, SMTP_FROM)".to_string());
            };
            let mut message = lettre::Message::builder()
                .from(email.from.clone())
                .subject(subject)
                .header(ContentType::TEXT_PLAIN);
            if let Some(id) = message_id {
                message = message.message_id(Some(format!("<{id}>")));
            }
            for address in to {
                let mailbox: Mailbox = address
                    .parse()
                    .map_err(|_| format!("invalid recipient address {address:?}"))?;
                message = message.to(mailbox);
            }
            let message = message
                .body(body.to_string())
                .map_err(|err| self.redact(&err.to_string()))?;
            match tokio::time::timeout(SEND_TIMEOUT, email.transport.send(message)).await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(err)) => Err(self.redact(&error_chain(&err))),
                Err(_) => Err("timed out after 20 s".to_string()),
            }
        })
    }

    /// Send one Telegram message.
    fn telegram_message<'a>(
        &'a self,
        chat: &'a str,
        thread: Option<&'a str>,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(token) = &self.telegram else {
                return Err("Telegram is not configured (TELEGRAM_BOT_TOKEN)".to_string());
            };
            let mut payload = serde_json::json!({ "chat_id": chat, "text": text });
            if let Some(thread) = thread.filter(|t| !t.is_empty()) {
                let id: i64 = thread
                    .parse()
                    .map_err(|_| format!("invalid topic id {thread:?}"))?;
                payload["message_thread_id"] = id.into();
            }
            let url = format!("{TELEGRAM_API}/bot{token}/sendMessage");
            let agent = self.agent.clone();
            let call = tokio::task::spawn_blocking(move || telegram_post(&agent, &url, &payload));
            match tokio::time::timeout(SEND_TIMEOUT, call).await {
                Ok(Ok(result)) => result.map_err(|err| self.redact(&err)),
                Ok(Err(_)) => Err("the Telegram request stopped unexpectedly".to_string()),
                Err(_) => Err("timed out after 20 s".to_string()),
            }
        })
    }

    /// Ask GitHub for the latest release.
    fn release(&self) -> BoxFuture<'_, Result<Release, String>> {
        Box::pin(async move {
            let agent = self.agent.clone();
            let call = tokio::task::spawn_blocking(move || release_get(&agent));
            match tokio::time::timeout(SEND_TIMEOUT, call).await {
                Ok(Ok(result)) => result.map_err(|err| self.redact(&err)),
                Ok(Err(_)) => Err("the GitHub request stopped unexpectedly".to_string()),
                Err(_) => Err("timed out after 20 s".to_string()),
            }
        })
    }
}

/// The most bytes read of a release reply (its notes can be long).
const RELEASE_BODY_LIMIT: u64 = 1024 * 1024;

/// Ask GitHub for the latest release (blocking).
fn release_get(agent: &ureq::Agent) -> Result<Release, String> {
    let mut response = agent
        .get(RELEASES_URL)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| err.to_string())?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(RELEASE_BODY_LIMIT)
        .read_to_string()
        .map_err(|err| err.to_string())?;
    let reply: serde_json::Value =
        serde_json::from_str(&body).map_err(|_| "the reply is not JSON".to_string())?;
    let tag = reply["tag_name"]
        .as_str()
        .ok_or_else(|| "the reply has no tag_name".to_string())?;
    Ok(Release {
        tag: tag.to_string(),
        url: reply["html_url"].as_str().unwrap_or_default().to_string(),
        prerelease: reply["prerelease"].as_bool().unwrap_or(false)
            || reply["draft"].as_bool().unwrap_or(false),
    })
}

/// Post to the Bot API (blocking). The error is the API's `description`,
/// else the HTTP status or the transport error.
fn telegram_post(
    agent: &ureq::Agent,
    url: &str,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let mut response = agent
        .post(url)
        .header("Content-Type", "application/json")
        .send(payload.to_string().as_bytes())
        .map_err(|err| err.to_string())?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .unwrap_or_default();
    let reply: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    if (200..300).contains(&status) && reply["ok"].as_bool() == Some(true) {
        return Ok(());
    }
    Err(reply["description"]
        .as_str()
        .map_or_else(|| format!("HTTP {status}"), str::to_string))
}

/// An error with its sources, joined by `: `.
fn error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(inner) = source {
        let text = inner.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = inner.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_removes_every_secret() {
        let out = redact("auth failed for bot123:ABC", &["123:ABC"]);
        assert_eq!(out, "auth failed for bot***");
        assert_eq!(
            redact("pass p and pa", &["", "p", "pa"]),
            "***ss *** and ***"
        );
        assert_eq!(redact("nothing", &[]), "nothing");
    }
}
