//! Runtime configuration, read from environment variables.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context, bail};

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
    /// Host is not served by this application.
    Unknown,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub mode: DeployMode,
    pub public_host: Option<String>,
    pub admin_host: Option<String>,
    pub pages_host: Option<String>,
    pub bind_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub database_path: PathBuf,
    pub worker_threads: usize,
}

impl Config {
    /// Read configuration from the process environment.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Build a configuration from any key/value lookup (used by tests).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let non_empty = |key: &str| {
            get(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let mode = non_empty("DEPLOY_MODE")
            .map(|v| v.parse())
            .transpose()?
            .unwrap_or(DeployMode::Local);

        let host = |key: &str| non_empty(key).map(|h| normalize_host(&h));
        let public_host = host("PUBLIC_HOST");
        let admin_host = host("ADMIN_HOST");
        let pages_host = host("PAGES_HOST");

        let bind_addr = non_empty("BIND_ADDR")
            .unwrap_or_else(|| "0.0.0.0:3000".to_string())
            .parse()
            .context("invalid BIND_ADDR")?;

        let data_dir = PathBuf::from(non_empty("DATA_DIR").unwrap_or_else(|| "./data".to_string()));
        let database_path = non_empty("DATABASE_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("featherpost.db"));

        let worker_threads = non_empty("WORKER_THREADS")
            .map(|v| v.parse::<usize>())
            .transpose()
            .context("invalid WORKER_THREADS")?
            .unwrap_or(2)
            .max(1);

        let cfg = Self {
            mode,
            public_host,
            admin_host,
            pages_host,
            bind_addr,
            data_dir,
            database_path,
            worker_threads,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> anyhow::Result<()> {
        match self.mode {
            DeployMode::Split => {
                let (Some(public), Some(admin), Some(pages)) =
                    (&self.public_host, &self.admin_host, &self.pages_host)
                else {
                    bail!("DEPLOY_MODE=split requires PUBLIC_HOST, ADMIN_HOST and PAGES_HOST");
                };
                if public == admin || public == pages || admin == pages {
                    bail!("PUBLIC_HOST, ADMIN_HOST and PAGES_HOST must be three different hosts");
                }
            }
            DeployMode::Single => {
                if self.public_host.is_none() {
                    bail!("DEPLOY_MODE=single requires PUBLIC_HOST");
                }
            }
            DeployMode::Local => {}
        }
        Ok(())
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
                    Site::Unknown
                }
            }
            DeployMode::Split => match host.as_deref() {
                Some(h) if Some(h) == self.public_host.as_deref() => Site::Public,
                Some(h) if Some(h) == self.admin_host.as_deref() => Site::Admin,
                _ => Site::Unknown,
            },
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg(vars: &[(&str, &str)]) -> anyhow::Result<Config> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| map.get(k).cloned())
    }

    fn split() -> Config {
        cfg(&[
            ("DEPLOY_MODE", "split"),
            ("PUBLIC_HOST", "blog.example.com"),
            ("ADMIN_HOST", "admin.example.com"),
            ("PAGES_HOST", "pages.example.com"),
        ])
        .unwrap()
    }

    #[test]
    fn defaults_to_local_mode() {
        let c = cfg(&[]).unwrap();
        assert_eq!(c.mode, DeployMode::Local);
        assert_eq!(c.classify(Some("192.168.1.10:3000")), Site::Combined);
        assert_eq!(c.database_path, PathBuf::from("./data/featherpost.db"));
        assert_eq!(c.worker_threads, 2);
    }

    #[test]
    fn split_routes_by_host() {
        let c = split();
        assert_eq!(c.classify(Some("blog.example.com")), Site::Public);
        assert_eq!(c.classify(Some("BLOG.example.com:443")), Site::Public);
        assert_eq!(c.classify(Some("admin.example.com")), Site::Admin);
        assert_eq!(c.classify(Some("pages.example.com")), Site::Unknown);
        assert_eq!(c.classify(Some("evil.test")), Site::Unknown);
        assert_eq!(c.classify(None), Site::Unknown);
    }

    #[test]
    fn split_requires_three_distinct_hosts() {
        assert!(cfg(&[("DEPLOY_MODE", "split"), ("PUBLIC_HOST", "a.test")]).is_err());
        assert!(
            cfg(&[
                ("DEPLOY_MODE", "split"),
                ("PUBLIC_HOST", "a.test"),
                ("ADMIN_HOST", "a.test"),
                ("PAGES_HOST", "p.test"),
            ])
            .is_err()
        );
    }

    #[test]
    fn single_mode_serves_one_host() {
        let c = cfg(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", "Example.com")]).unwrap();
        assert_eq!(c.classify(Some("example.com")), Site::Combined);
        assert_eq!(c.classify(Some("other.com")), Site::Unknown);
        assert!(cfg(&[("DEPLOY_MODE", "single")]).is_err());
    }

    #[test]
    fn rejects_unknown_mode() {
        assert!(cfg(&[("DEPLOY_MODE", "cluster")]).is_err());
    }

    #[test]
    fn normalizes_hosts() {
        assert_eq!(normalize_host("Example.COM:8080"), "example.com");
        assert_eq!(normalize_host("example.com."), "example.com");
        assert_eq!(normalize_host("[::1]:3000"), "::1");
        assert_eq!(normalize_host("localhost"), "localhost");
    }
}
