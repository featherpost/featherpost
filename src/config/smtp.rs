//! The alert email server's URL.

use anyhow::bail;

/// How an SMTP connection is secured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpSecurity {
    /// `smtps://`: TLS from the first byte (port 465 by default).
    Tls,
    /// `smtp://`: STARTTLS, required (port 587 by default).
    StartTls,
}

/// A parsed `SMTP_URL`: `smtps://user:pass@host:465` or
/// `smtp://user:pass@host:587`. User and password are percent-decoded; a
/// password without a user is refused.
pub struct SmtpUrl {
    pub security: SmtpSecurity,
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub password: Option<String>,
    /// The password as written in the URL (percent-encoded), if any.
    raw_password: Option<String>,
}

impl SmtpUrl {
    /// Parse an SMTP URL. The error never quotes the value.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let expected = "expected smtps://user:pass@host:465 or smtp://user:pass@host:587";
        let url =
            url::Url::parse(text).map_err(|_| anyhow::anyhow!("invalid SMTP_URL ({expected})"))?;
        let security = match url.scheme() {
            "smtps" => SmtpSecurity::Tls,
            "smtp" => SmtpSecurity::StartTls,
            _ => bail!("invalid SMTP_URL: the scheme must be smtps or smtp ({expected})"),
        };
        let host = match url.host_str() {
            Some(host) if !host.is_empty() => host.trim_start_matches('[').trim_end_matches(']'),
            _ => bail!("invalid SMTP_URL: no host ({expected})"),
        };
        let decode = |s: &str| {
            percent_encoding::percent_decode_str(s)
                .decode_utf8_lossy()
                .into_owned()
        };
        let user = Some(url.username()).filter(|u| !u.is_empty()).map(decode);
        let raw_password = url.password().map(str::to_string);
        if user.is_none() && raw_password.as_deref().is_some_and(|p| !p.is_empty()) {
            bail!("invalid SMTP_URL: a password needs a user name ({expected})");
        }
        Ok(Self {
            security,
            host: host.to_string(),
            port: url.port(),
            user,
            password: raw_password.as_deref().map(decode),
            raw_password,
        })
    }

    /// The password, decoded and as written, to keep out of error texts.
    pub fn secrets(&self) -> Vec<String> {
        [self.password.clone(), self.raw_password.clone()]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect()
    }
}
