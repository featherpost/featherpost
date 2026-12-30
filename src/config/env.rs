//! Reading the configuration from the environment, and checking it.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, bail};

use super::Secret;
use super::backup::{BackupConfig, GoogleClient, parse_backup, parse_google};
use super::heartbeat::{HeartbeatConfig, parse_heartbeat};
use super::proxies::TrustedProxies;
use super::sites::{DeployMode, Site, is_domain, normalize_host};
use super::smtp::SmtpUrl;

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
    /// The portfolio's own domain (`PORTFOLIO_HOST`), the only place readers
    /// can open that page; always `None` in local mode, where one address
    /// answers for every host.
    pub portfolio_host: Option<String>,
    pub bind_addr: SocketAddr,
    /// Where `/metrics` listens (`METRICS_ADDR`); off when unset.
    pub metrics_addr: Option<SocketAddr>,
    pub data_dir: PathBuf,
    pub database_path: PathBuf,
    pub worker_threads: usize,
    /// Signing key (preview links from M4). Required in split and single mode.
    pub session_secret: Option<Secret>,
    /// Memory budget, in MiB, of the pixels of one image while the media
    /// job makes its variants (`MEDIA_DECODE_BUDGET_MIB`).
    pub media_decode_budget_mib: u32,
    /// Alert email server (`SMTP_URL`), checked at start with
    /// [`SmtpUrl::parse`]; it may hold a password.
    pub smtp_url: Option<Secret>,
    /// Sender of alert emails (`SMTP_FROM`), `a@b` or `Name <a@b>`.
    pub smtp_from: Option<String>,
    /// Telegram bot token for alerts (`TELEGRAM_BOT_TOKEN`).
    pub telegram_bot_token: Option<Secret>,
    /// Google OAuth client (`GOOGLE_CLIENT_ID` + `GOOGLE_CLIENT_SECRET`),
    /// shared by the Drive backup destination and Google sign-in.
    pub google: Option<GoogleClient>,
    /// Backup destinations and encryption (`BACKUP_*`).
    pub backup: BackupConfig,
    /// The heartbeat (`HEARTBEAT_URL`, `HEARTBEAT_INTERVAL_MINUTES`); off
    /// when unset.
    pub heartbeat: Option<HeartbeatConfig>,
    /// The peers whose `X-Forwarded-For` gives the client address (`TRUSTED_PROXIES`).
    pub trusted_proxies: TrustedProxies,
    /// The theme store in the admin (`THEME_STORE`, on unless `off`).
    pub theme_store: bool,
}

/// The secrets that may also be read from a file named by `<NAME>_FILE`.
pub const FILE_SECRETS: [&str; 7] = [
    "SESSION_SECRET",
    "GOOGLE_CLIENT_SECRET",
    "BACKUP_S3_SECRET_KEY",
    "BACKUP_PASSPHRASE",
    "SMTP_URL",
    "TELEGRAM_BOT_TOKEN",
    "HEARTBEAT_URL",
];

impl Config {
    /// Read configuration from the process environment.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Build a configuration from any key/value lookup (used by tests).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        // Each secret may come from a file instead (`NAME_FILE`, as Docker
        // secrets give them); the file wins when both are set. Only the
        // line ending at its end is removed: a passphrase keeps its spaces.
        let mut from_files = std::collections::HashMap::new();
        for name in FILE_SECRETS {
            let key = format!("{name}_FILE");
            let Some(path) = lookup(&key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
            else {
                continue;
            };
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {key} {path}"))?;
            from_files.insert(name, text.trim_end_matches(['\r', '\n']).to_string());
        }
        let get = |key: &str| from_files.get(key).cloned().or_else(|| lookup(key));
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
        let portfolio_host = non_empty("PORTFOLIO_HOST")
            // As written, a port included: Caddy reads the same value.
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|_| mode != DeployMode::Local);

        let bind_addr = non_empty("BIND_ADDR")
            .unwrap_or_else(|| "0.0.0.0:3000".to_string())
            .parse()
            .context("invalid BIND_ADDR")?;
        let metrics_addr = non_empty("METRICS_ADDR")
            .map(|addr| addr.parse::<SocketAddr>())
            .transpose()
            .context("invalid METRICS_ADDR")?;
        if metrics_addr.is_some_and(|addr| addr == bind_addr) {
            anyhow::bail!("METRICS_ADDR must differ from BIND_ADDR");
        }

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

        let session_secret = non_empty("SESSION_SECRET").map(|v| Secret(v.into_bytes()));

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

        let smtp_url = non_empty("SMTP_URL");
        if let Some(url) = &smtp_url {
            SmtpUrl::parse(url)?;
        }
        let smtp_from = non_empty("SMTP_FROM");
        if let Some(from) = &smtp_from
            && from.parse::<lettre::message::Mailbox>().is_err()
        {
            bail!(
                "invalid SMTP_FROM (expected an address such as alerts@example.com or \
                   \"Blog <alerts@example.com>\")"
            );
        }
        let telegram_bot_token = non_empty("TELEGRAM_BOT_TOKEN").map(|v| Secret(v.into_bytes()));

        let google = parse_google(&non_empty)?;
        let backup = parse_backup(&get, &non_empty)?;
        let heartbeat = parse_heartbeat(&non_empty)?;
        let trusted_proxies = TrustedProxies::parse(non_empty("TRUSTED_PROXIES").as_deref())?;
        let theme_store = match non_empty("THEME_STORE").as_deref() {
            None | Some("on") => true,
            Some("off") => false,
            Some(other) => anyhow::bail!("invalid THEME_STORE {other:?}: use on or off"),
        };

        let cfg = Self {
            mode,
            public_host,
            admin_host,
            pages_host,
            portfolio_host,
            bind_addr,
            metrics_addr,
            data_dir,
            database_path,
            worker_threads,
            session_secret,
            media_decode_budget_mib,
            smtp_url: smtp_url.map(|v| Secret(v.into_bytes())),
            smtp_from,
            telegram_bot_token,
            google,
            backup,
            heartbeat,
            trusted_proxies,
            theme_store,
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
        if let Some(portfolio) = &self.portfolio_host {
            if !is_domain(portfolio) {
                bail!(
                    "invalid PORTFOLIO_HOST {portfolio:?} (expected a domain such as \
                     me.example.com, without a port or a path; other letters than a-z as xn--...)"
                );
            }
            // Only the hosts of this mode count: the others are ignored.
            if self.classify(Some(portfolio)) != Site::Portfolio {
                bail!("PORTFOLIO_HOST must differ from PUBLIC_HOST, ADMIN_HOST and PAGES_HOST");
            }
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
}
