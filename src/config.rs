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
    /// The files of HTML posts only (split mode).
    Pages,
    /// Host is not served by this application.
    Unknown,
}

/// A secret value whose `Debug` output never shows it.
#[derive(Clone)]
pub struct Secret(Vec<u8>);

impl Secret {
    /// The secret bytes. Never log them.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(**redacted**)")
    }
}

const MIN_SECRET_BYTES: usize = 32;

/// Default of `MEDIA_DECODE_BUDGET_MIB`: what the pixels of one image may
/// take while its variants are made. 180 MiB fits every 40 MP RGB photo up
/// to 9:16 and keeps the app under a 256 MiB container (docs/benchmarks.md).
pub const DEFAULT_MEDIA_DECODE_BUDGET_MIB: u32 = 180;

/// Accepted values of `MEDIA_DECODE_BUDGET_MIB`.
pub const MEDIA_DECODE_BUDGET_MIB_RANGE: std::ops::RangeInclusive<u32> = 64..=4096;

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
    /// Signing key (preview links from M4). Required in split and single mode.
    pub session_secret: Option<Secret>,
    /// Memory budget, in MiB, of the pixels of one image while the media
    /// job makes its variants (`MEDIA_DECODE_BUDGET_MIB`).
    pub media_decode_budget_mib: u32,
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

        let session_secret = match non_empty("SESSION_SECRET_FILE") {
            Some(path) => {
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("cannot read SESSION_SECRET_FILE {path}"))?;
                Some(text.trim().to_string()).filter(|v| !v.is_empty())
            }
            None => non_empty("SESSION_SECRET"),
        }
        .map(|v| Secret(v.into_bytes()));

        let media_decode_budget_mib = match non_empty("MEDIA_DECODE_BUDGET_MIB") {
            None => DEFAULT_MEDIA_DECODE_BUDGET_MIB,
            Some(v) => match v.parse::<u32>() {
                Ok(mib) if MEDIA_DECODE_BUDGET_MIB_RANGE.contains(&mib) => mib,
                _ => bail!(
                    "invalid MEDIA_DECODE_BUDGET_MIB {v:?} (expected a whole number of MiB \
                     from {} to {})",
                    MEDIA_DECODE_BUDGET_MIB_RANGE.start(),
                    MEDIA_DECODE_BUDGET_MIB_RANGE.end()
                ),
            },
        };

        let cfg = Self {
            mode,
            public_host,
            admin_host,
            pages_host,
            bind_addr,
            data_dir,
            database_path,
            worker_threads,
            session_secret,
            media_decode_budget_mib,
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
        let secret_ok = self
            .session_secret
            .as_ref()
            .is_some_and(|s| s.expose().len() >= MIN_SECRET_BYTES);
        if self.mode != DeployMode::Local && !secret_ok {
            bail!(
                "SESSION_SECRET must be at least 32 bytes in split and single mode \
                 (generate one with: openssl rand -hex 32)"
            );
        }
        Ok(())
    }

    /// Where uploaded themes are installed: `DATA_DIR/themes`, one folder
    /// per name, one sub-folder per version.
    pub fn themes_dir(&self) -> PathBuf {
        self.data_dir.join("themes")
    }

    /// Where the files of HTML posts live: `DATA_DIR/pages`, one folder per
    /// post, one sub-folder per version (`<post_id>/v<n>/`).
    pub fn pages_dir(&self) -> PathBuf {
        self.data_dir.join("pages")
    }

    /// Where uploaded images live: `DATA_DIR/media`.
    pub fn media_dir(&self) -> PathBuf {
        self.data_dir.join("media")
    }

    /// Working space of uploads in progress: `DATA_DIR/tmp`.
    pub fn tmp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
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
                Some(h) if Some(h) == self.pages_host.as_deref() => Site::Pages,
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

    const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    const SPLIT: [(&str, &str); 4] = [
        ("DEPLOY_MODE", "split"),
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", "admin.example.com"),
        ("PAGES_HOST", "pages.example.com"),
    ];

    fn split() -> Config {
        let mut vars = SPLIT.to_vec();
        vars.push(("SESSION_SECRET", SECRET));
        cfg(&vars).unwrap()
    }

    #[test]
    fn defaults_to_local_mode() {
        let c = cfg(&[]).unwrap();
        assert_eq!(c.mode, DeployMode::Local);
        assert_eq!(c.classify(Some("192.168.1.10:3000")), Site::Combined);
        assert_eq!(c.database_path, PathBuf::from("./data/featherpost.db"));
        assert_eq!(c.worker_threads, 2);
        assert_eq!(c.media_decode_budget_mib, 180);
    }

    #[test]
    fn media_decode_budget_is_read_in_range() {
        let budget = |v: &str| cfg(&[("MEDIA_DECODE_BUDGET_MIB", v)]);
        assert_eq!(budget("300").unwrap().media_decode_budget_mib, 300);
        assert_eq!(budget(" 64 ").unwrap().media_decode_budget_mib, 64);
        assert_eq!(budget("4096").unwrap().media_decode_budget_mib, 4096);
        assert_eq!(budget("").unwrap().media_decode_budget_mib, 180);
        for bad in ["63", "4097", "0", "-1", "180MiB", "1.5", "lots"] {
            let err = budget(bad).unwrap_err().to_string();
            assert!(
                err.contains("invalid MEDIA_DECODE_BUDGET_MIB"),
                "{bad}: {err}"
            );
            assert!(err.contains("from 64 to 4096"), "{bad}: {err}");
        }
    }

    #[test]
    fn split_routes_by_host() {
        let c = split();
        assert_eq!(c.classify(Some("blog.example.com")), Site::Public);
        assert_eq!(c.classify(Some("BLOG.example.com:443")), Site::Public);
        assert_eq!(c.classify(Some("admin.example.com")), Site::Admin);
        assert_eq!(c.classify(Some("pages.example.com")), Site::Pages);
        assert_eq!(c.classify(Some("Pages.Example.com:443")), Site::Pages);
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
        let c = cfg(&[
            ("DEPLOY_MODE", "single"),
            ("PUBLIC_HOST", "Example.com"),
            ("SESSION_SECRET", SECRET),
        ])
        .unwrap();
        assert_eq!(c.classify(Some("example.com")), Site::Combined);
        assert_eq!(c.classify(Some("other.com")), Site::Unknown);
        assert!(cfg(&[("DEPLOY_MODE", "single")]).is_err());
    }

    #[test]
    fn split_requires_session_secret() {
        let err = cfg(&SPLIT).unwrap_err().to_string();
        assert!(
            err.contains("SESSION_SECRET must be at least 32 bytes"),
            "{err}"
        );
        assert!(cfg(&[]).unwrap().session_secret.is_none());
    }

    #[test]
    fn short_secret_rejected() {
        let mut vars = SPLIT.to_vec();
        vars.push(("SESSION_SECRET", "too-short"));
        assert!(cfg(&vars).is_err());
    }

    #[test]
    fn secret_file_read() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, format!("{SECRET}\n").as_bytes()).unwrap();
        let path = file.path().to_string_lossy().into_owned();
        let mut vars = SPLIT.to_vec();
        vars.push(("SESSION_SECRET_FILE", &path));
        let c = cfg(&vars).unwrap();
        assert_eq!(c.session_secret.unwrap().expose(), SECRET.as_bytes());
        let mut vars = SPLIT.to_vec();
        vars.push(("SESSION_SECRET_FILE", "/nonexistent/secret"));
        assert!(cfg(&vars).is_err());
    }

    #[test]
    fn debug_redacts_secret() {
        let text = format!("{:?}", split());
        assert!(!text.contains(SECRET));
        assert!(text.contains("Secret(**redacted**)"));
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
