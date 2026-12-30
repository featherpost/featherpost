//! The deploy mode, the hosts it serves and the origins built from them.

use std::str::FromStr;

use anyhow::bail;

use super::Config;

/// How the instance is exposed to the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployMode {
    /// Three origins: public blog, admin and static HTML pages each on their own host.
    Split,
    /// One host: admin under `/admin`, HTML pages under `/p/` with a CSP sandbox.
    Single,
    /// Local / LAN testing: any host is accepted, behaves like `Single`.
    Local,
}

impl FromStr for DeployMode {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "split" => Ok(Self::Split),
            "single" => Ok(Self::Single),
            "local" => Ok(Self::Local),
            other => bail!("invalid DEPLOY_MODE {other:?} (expected split, single or local)"),
        }
    }
}

/// Which part of the application a request belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    /// Public blog only (`/admin` is not served).
    Public,
    /// Admin only.
    Admin,
    /// Public blog and admin on the same host (single / local mode).
    Combined,
    /// The files of HTML posts only (split mode).
    Pages,
    /// The portfolio's own domain: that page only (split and single mode).
    Portfolio,
    /// Host is not served by this application.
    Unknown,
}

impl Config {
    /// `https://{host}` of the blog: `PUBLIC_HOST` in split and single
    /// mode; `None` locally, where the request's own host is used.
    pub fn public_origin(&self) -> Option<String> {
        match self.mode {
            DeployMode::Split | DeployMode::Single => https(self.public_host.as_deref()),
            DeployMode::Local => None,
        }
    }

    /// `https://{host}` of the admin: `ADMIN_HOST` in split mode, the one
    /// host (`PUBLIC_HOST`) in single mode; `None` locally.
    pub fn admin_origin(&self) -> Option<String> {
        match self.mode {
            DeployMode::Split => https(self.admin_host.as_deref()),
            DeployMode::Single => https(self.public_host.as_deref()),
            DeployMode::Local => None,
        }
    }

    /// `https://{PAGES_HOST}` in split mode, where HTML posts have their own
    /// host; `None` otherwise (they are under `/p/` of the blog).
    pub fn pages_origin(&self) -> Option<String> {
        match self.mode {
            DeployMode::Split => https(self.pages_host.as_deref()),
            DeployMode::Single | DeployMode::Local => None,
        }
    }

    /// [`Config::public_origin`] when the blog has a host of its own, apart
    /// from the admin (split mode): links from the admin to the blog need it
    /// then, and stay relative otherwise.
    pub fn separate_public_origin(&self) -> Option<String> {
        self.public_origin()
            .filter(|_| self.mode == DeployMode::Split)
    }
    /// Decide which site a request host belongs to.
    pub fn classify(&self, host: Option<&str>) -> Site {
        let host = host.map(normalize_host);
        match self.mode {
            DeployMode::Local => Site::Combined,
            DeployMode::Single => {
                if host.as_deref() == self.public_host.as_deref() {
                    Site::Combined
                } else {
                    self.portfolio_or_unknown(host.as_deref())
                }
            }
            DeployMode::Split => match host.as_deref() {
                Some(h) if Some(h) == self.public_host.as_deref() => Site::Public,
                Some(h) if Some(h) == self.admin_host.as_deref() => Site::Admin,
                Some(h) if Some(h) == self.pages_host.as_deref() => Site::Pages,
                other => self.portfolio_or_unknown(other),
            },
        }
    }

    fn portfolio_or_unknown(&self, host: Option<&str>) -> Site {
        if host.is_some() && host == self.portfolio_host.as_deref() {
            Site::Portfolio
        } else {
            Site::Unknown
        }
    }

    /// `https://{PORTFOLIO_HOST}`, where readers open the portfolio; `None`
    /// without one: then nobody can.
    pub fn portfolio_origin(&self) -> Option<String> {
        https(self.portfolio_host.as_deref())
    }
}

/// Whether `host` (normalized) is a domain name: ASCII labels of letters,
/// digits and hyphens, at least two, the last not a number (an IP address).
/// The portfolio's goes into a policy and into redirects.
pub(super) fn is_domain(host: &str) -> bool {
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let last = host.rsplit('.').next().unwrap_or_default();
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(label)
        && !last.bytes().all(|b| b.is_ascii_digit())
}

/// Lowercase a host and strip any port and trailing dot.
pub fn normalize_host(host: &str) -> String {
    let host = host.trim().to_ascii_lowercase();
    let without_port = if let Some(rest) = host.strip_prefix('[') {
        // IPv6 literal: [::1]:3000
        rest.split(']').next().unwrap_or(rest).to_string()
    } else {
        host.rsplit_once(':')
            .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
            .map(|(h, _)| h.to_string())
            .unwrap_or(host)
    };
    without_port.trim_end_matches('.').to_string()
}

impl Config {
    /// A warning for start-up when the app runs in `local` mode (the
    /// image's default) on an address other machines can reach: local mode
    /// has no HTTPS-only cookies and no separate origin for HTML posts, so
    /// it is meant for one's own machine, not for a server.
    pub fn exposure_warning(&self) -> Option<&'static str> {
        (self.mode == DeployMode::Local && !self.bind_addr.ip().is_loopback()).then_some(
            "DEPLOY_MODE is local (the image's default) and the app listens on every address: \
             fine for trying it on your own machine; on a server set DEPLOY_MODE=split or single",
        )
    }
}

/// `https://{host}`, for a configured host.
fn https(host: Option<&str>) -> Option<String> {
    host.map(|host| format!("https://{host}"))
}
