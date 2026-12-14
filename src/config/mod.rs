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
    /// Wrap secret bytes (tests and callers that build a config by hand).
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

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
}

/// Backup settings from the environment. Each part is optional.
#[derive(Debug, Clone)]
pub struct BackupConfig {
    /// S3-compatible destination (`BACKUP_S3_*`).
    pub s3: Option<S3Config>,
    /// Encryption passphrase (`BACKUP_PASSPHRASE`, at least 12 characters).
    pub passphrase: Option<Secret>,
}

/// The Google OAuth client.
#[derive(Debug, Clone)]
pub struct GoogleClient {
    pub client_id: String,
    pub client_secret: Secret,
}

/// An S3-compatible backup destination.
#[derive(Debug, Clone)]
pub struct S3Config {
    pub endpoint: url::Url,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: Secret,
    /// Key prefix, always ending in `/`.
    pub prefix: String,
}

/// The secrets that may also be read from a file named by `<NAME>_FILE`.
pub const FILE_SECRETS: [&str; 6] = [
    "SESSION_SECRET",
    "GOOGLE_CLIENT_SECRET",
    "BACKUP_S3_SECRET_KEY",
    "BACKUP_PASSPHRASE",
    "SMTP_URL",
    "TELEGRAM_BOT_TOKEN",
];

/// Shortest accepted `BACKUP_PASSPHRASE`, in characters.
const MIN_PASSPHRASE_CHARS: usize = 12;

/// The Google OAuth client: both variables or neither. The error never
/// quotes a value.
fn parse_google(
    non_empty: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<GoogleClient>> {
    Ok(
        match (
            non_empty("GOOGLE_CLIENT_ID"),
            non_empty("GOOGLE_CLIENT_SECRET"),
        ) {
            (Some(client_id), Some(secret)) => Some(GoogleClient {
                client_id,
                client_secret: Secret(secret.into_bytes()),
            }),
            (None, None) => None,
            (Some(_), None) => bail!("GOOGLE_CLIENT_ID is set but GOOGLE_CLIENT_SECRET is missing"),
            (None, Some(_)) => bail!("GOOGLE_CLIENT_SECRET is set but GOOGLE_CLIENT_ID is missing"),
        },
    )
}

/// The variables S3 backups need: all four or none.
const S3_VARS: [&str; 4] = [
    "BACKUP_S3_ENDPOINT",
    "BACKUP_S3_BUCKET",
    "BACKUP_S3_ACCESS_KEY",
    "BACKUP_S3_SECRET_KEY",
];

fn parse_backup(
    get: &impl Fn(&str) -> Option<String>,
    non_empty: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<BackupConfig> {
    let s3 = match (
        non_empty("BACKUP_S3_ENDPOINT"),
        non_empty("BACKUP_S3_BUCKET"),
        non_empty("BACKUP_S3_ACCESS_KEY"),
        non_empty("BACKUP_S3_SECRET_KEY"),
    ) {
        (Some(endpoint), Some(bucket), Some(access_key), Some(secret_key)) => {
            let endpoint = parse_s3_endpoint(&endpoint)?;
            let mut prefix = non_empty("BACKUP_S3_PREFIX").unwrap_or_else(|| "featherpost/".into());
            if !prefix.ends_with('/') {
                prefix.push('/');
            }
            Some(S3Config {
                endpoint,
                bucket,
                region: non_empty("BACKUP_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
                access_key,
                secret_key: Secret(secret_key.into_bytes()),
                prefix,
            })
        }
        (None, None, None, None) => None,
        _ => {
            let missing: Vec<&str> = S3_VARS
                .into_iter()
                .filter(|name| non_empty(name).is_none())
                .collect();
            bail!(
                "S3 backups need all of {}; missing: {}",
                S3_VARS.join(", "),
                missing.join(", ")
            )
        }
    };

    // Used exactly as given: no trimming (empty counts as unset).
    let passphrase = match get("BACKUP_PASSPHRASE").filter(|p| !p.is_empty()) {
        Some(p) if p.chars().count() < MIN_PASSPHRASE_CHARS => {
            bail!("BACKUP_PASSPHRASE needs at least {MIN_PASSPHRASE_CHARS} characters")
        }
        other => other.map(|p| Secret(p.into_bytes())),
    };

    Ok(BackupConfig { s3, passphrase })
}

/// `https://` anywhere, or `http://` only to a loopback host. The error
/// never quotes the value.
fn parse_s3_endpoint(text: &str) -> anyhow::Result<url::Url> {
    let expected = "expected https://host, or http:// to localhost / 127.0.0.1 / [::1]";
    let url = url::Url::parse(text)
        .map_err(|_| anyhow::anyhow!("invalid BACKUP_S3_ENDPOINT ({expected})"))?;
    let ok = match url.scheme() {
        "https" => url.host_str().is_some_and(|h| !h.is_empty()),
        "http" => match url.host() {
            Some(url::Host::Domain(d)) => d == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    };
    if !ok || !url.username().is_empty() || url.password().is_some() {
        bail!("invalid BACKUP_S3_ENDPOINT ({expected}; no user name or password in it)");
    }
    Ok(url)
}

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

        let cfg = Self {
            mode,
            public_host,
            admin_host,
            pages_host,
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

    /// Secrets kept on disk (the Drive token): `DATA_DIR/secrets`.
    pub fn secrets_dir(&self) -> PathBuf {
        self.data_dir.join("secrets")
    }

    /// Working space of backup runs: `DATA_DIR/tmp/backup`.
    pub fn backup_tmp_dir(&self) -> PathBuf {
        self.tmp_dir().join("backup")
    }

    /// Working space of an export (a full copy for download):
    /// `DATA_DIR/tmp/export`.
    pub fn export_tmp_dir(&self) -> PathBuf {
        self.tmp_dir().join("export")
    }

    /// Uploads streamed to disk before they are unpacked (HTML posts);
    /// emptied at start-up.
    pub fn upload_tmp_dir(&self) -> PathBuf {
        self.tmp_dir().join("upload")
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

    #[test]
    fn origins_follow_the_mode() {
        let hosts = [
            ("PUBLIC_HOST", "blog.example.com"),
            ("ADMIN_HOST", "admin.example.com"),
            ("PAGES_HOST", "pages.example.com"),
            ("SESSION_SECRET", "0123456789abcdef0123456789abcdef"),
        ];
        let with = |mode: &str| {
            let mut vars = vec![("DEPLOY_MODE", mode)];
            vars.extend_from_slice(&hosts);
            if mode != "split" {
                vars.retain(|(k, _)| !matches!(*k, "ADMIN_HOST" | "PAGES_HOST"));
            }
            if mode == "local" {
                vars.retain(|(k, _)| *k == "DEPLOY_MODE");
            }
            cfg(&vars).unwrap()
        };
        let some = |s: &str| Some(s.to_string());
        let split = with("split");
        assert_eq!(split.public_origin(), some("https://blog.example.com"));
        assert_eq!(split.admin_origin(), some("https://admin.example.com"));
        assert_eq!(split.pages_origin(), some("https://pages.example.com"));
        assert_eq!(
            split.separate_public_origin(),
            some("https://blog.example.com")
        );
        let single = with("single");
        assert_eq!(single.public_origin(), some("https://blog.example.com"));
        assert_eq!(single.admin_origin(), some("https://blog.example.com"));
        assert_eq!(single.pages_origin(), None);
        assert_eq!(single.separate_public_origin(), None);
        let local = with("local");
        assert_eq!(local.public_origin(), None);
        assert_eq!(local.admin_origin(), None);
        assert_eq!(local.pages_origin(), None);
    }

    #[test]
    fn metrics_addr_is_optional_and_apart_from_bind_addr() {
        let with = |extra: &[(&str, &str)]| {
            let mut vars = vec![("BIND_ADDR", "127.0.0.1:3000")];
            vars.extend_from_slice(extra);
            cfg(&vars)
        };
        assert_eq!(with(&[]).unwrap().metrics_addr, None);
        assert_eq!(
            with(&[("METRICS_ADDR", "127.0.0.1:9100")])
                .unwrap()
                .metrics_addr,
            Some("127.0.0.1:9100".parse().unwrap())
        );
        assert!(with(&[("METRICS_ADDR", "127.0.0.1:3000")]).is_err());
        assert!(with(&[("METRICS_ADDR", "nope")]).is_err());
    }

    #[test]
    fn local_mode_on_every_address_is_warned() {
        let warned = |vars: &[(&str, &str)]| cfg(vars).unwrap().exposure_warning().is_some();
        assert!(warned(&[("BIND_ADDR", "0.0.0.0:3000")]));
        assert!(!warned(&[("BIND_ADDR", "127.0.0.1:3000")]));
        let mut split = SPLIT.to_vec();
        split.push(("SESSION_SECRET", SECRET));
        split.push(("BIND_ADDR", "0.0.0.0:3000"));
        assert!(!warned(&split));
    }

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
    fn every_secret_reads_from_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path.to_string_lossy().into_owned()
        };
        // Spaces are kept (a passphrase is used exactly), the newline goes.
        let pp = write("pp", " twelve chars or more \n");
        let s3 = write("s3", "s3-secret\r\n");
        let google = write("google", "google-secret\n");
        let smtp = write("smtp", "smtps://u:p@mail.example.com:465\n");
        let telegram = write("telegram", "123:abc\n");
        let mut vars: Vec<(&str, &str)> = Vec::new();
        vars.extend([
            ("BACKUP_PASSPHRASE", "ignored: the file wins"),
            ("BACKUP_PASSPHRASE_FILE", pp.as_str()),
            ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
            ("BACKUP_S3_BUCKET", "b"),
            ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
            ("BACKUP_S3_SECRET_KEY_FILE", s3.as_str()),
            ("GOOGLE_CLIENT_ID", "id"),
            ("GOOGLE_CLIENT_SECRET_FILE", google.as_str()),
            ("SMTP_URL_FILE", smtp.as_str()),
            ("TELEGRAM_BOT_TOKEN_FILE", telegram.as_str()),
        ]);
        let c = cfg(&vars).unwrap();
        assert_eq!(
            c.backup.passphrase.unwrap().expose(),
            b" twelve chars or more "
        );
        assert_eq!(c.backup.s3.unwrap().secret_key.expose(), b"s3-secret");
        assert_eq!(c.google.unwrap().client_secret.expose(), b"google-secret");
        assert_eq!(
            c.smtp_url.unwrap().expose(),
            b"smtps://u:p@mail.example.com:465"
        );
        assert_eq!(c.telegram_bot_token.unwrap().expose(), b"123:abc");

        let err = format!(
            "{:#}",
            cfg(&[("BACKUP_PASSPHRASE_FILE", "/nonexistent/pp")]).unwrap_err()
        );
        assert!(err.contains("cannot read BACKUP_PASSPHRASE_FILE"), "{err}");
    }

    #[test]
    fn partial_s3_settings_stop_startup() {
        let mut vars: Vec<(&str, &str)> = Vec::new();
        vars.extend([
            ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
            ("BACKUP_S3_BUCKET", "b"),
            ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
            ("BACKUP_S3_SECRET", "typo: not the right name"),
        ]);
        let err = cfg(&vars).unwrap_err().to_string();
        assert!(err.contains("missing: BACKUP_S3_SECRET_KEY"), "{err}");
        assert!(!err.contains("typo"), "{err}");
    }

    #[test]
    fn debug_redacts_secret() {
        let text = format!("{:?}", split());
        assert!(!text.contains(SECRET));
        assert!(text.contains("Secret(**redacted**)"));
    }

    #[test]
    fn smtp_settings_are_checked_without_quoting_them() {
        for (key, bad) in [
            ("SMTP_URL", "ftp://x"),
            ("SMTP_URL", "not a url hunter2"),
            ("SMTP_URL", "smtps:///nohost"),
            // A password without a user would be ignored.
            ("SMTP_URL", "smtps://:hunter2@mail.example.com:465"),
            ("SMTP_FROM", "nobody hunter2"),
        ] {
            let err = format!("{:#}", cfg(&[(key, bad)]).unwrap_err());
            assert!(err.contains(key), "{key}: {err}");
            assert!(!err.contains(bad), "{key}: {err}");
        }
        let c = cfg(&[
            ("SMTP_URL", "smtps://me%40x.org:p%2Bss@mail.example.com:465"),
            ("SMTP_FROM", "Blog <alerts@example.com>"),
            ("TELEGRAM_BOT_TOKEN", "123:ABCsecret"),
        ])
        .unwrap();
        let text = format!("{c:?}");
        assert!(
            !text.contains("p%2Bss") && !text.contains("123:ABCsecret"),
            "{text}"
        );
        let url = std::str::from_utf8(c.smtp_url.as_ref().unwrap().expose()).unwrap();
        let url = SmtpUrl::parse(url).unwrap();
        assert_eq!(url.security, SmtpSecurity::Tls);
        assert_eq!(url.host, "mail.example.com");
        assert_eq!(url.port, Some(465));
        assert_eq!(url.user.as_deref(), Some("me@x.org"));
        assert_eq!(url.password.as_deref(), Some("p+ss"));
        assert_eq!(url.secrets(), ["p+ss", "p%2Bss"]);
        let plain = SmtpUrl::parse("smtp://mail.example.com").unwrap();
        assert_eq!(plain.security, SmtpSecurity::StartTls);
        assert_eq!((plain.port, plain.user, plain.password), (None, None, None));
    }

    const S3_VARS: [(&str, &str); 4] = [
        ("BACKUP_S3_ENDPOINT", "https://x.r2.cloudflarestorage.com"),
        ("BACKUP_S3_BUCKET", "blog-backups"),
        ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
        ("BACKUP_S3_SECRET_KEY", "s3-secret-value"),
    ];

    #[test]
    fn s3_config_needs_all_four() {
        let c = cfg(&S3_VARS).unwrap();
        let s3 = c.backup.s3.expect("all four set");
        assert_eq!(s3.bucket, "blog-backups");
        assert_eq!(s3.access_key, "AKIAEXAMPLE");
        assert_eq!(s3.secret_key.expose(), b"s3-secret-value");
        // Three of four is a mistake, not "no S3": startup stops and names
        // the missing variable.
        for (name, _) in S3_VARS {
            let vars: Vec<_> = S3_VARS.into_iter().filter(|(k, _)| *k != name).collect();
            let err = cfg(&vars).unwrap_err().to_string();
            assert!(err.ends_with(&format!("missing: {name}")), "{err}");
        }
        assert!(cfg(&[]).unwrap().backup.s3.is_none());
    }

    #[test]
    fn s3_defaults() {
        let s3 = cfg(&S3_VARS).unwrap().backup.s3.unwrap();
        assert_eq!(s3.region, "us-east-1");
        assert_eq!(s3.prefix, "featherpost/");
        let mut vars = S3_VARS.to_vec();
        vars.extend([
            ("BACKUP_S3_PREFIX", "blog/main"),
            ("BACKUP_S3_REGION", "auto"),
        ]);
        let s3 = cfg(&vars).unwrap().backup.s3.unwrap();
        assert_eq!(s3.prefix, "blog/main/");
        assert_eq!(s3.region, "auto");
        let mut vars = S3_VARS.to_vec();
        vars.push(("BACKUP_S3_PREFIX", "blog/"));
        assert_eq!(cfg(&vars).unwrap().backup.s3.unwrap().prefix, "blog/");
    }

    #[test]
    fn s3_endpoint_https_or_loopback_http() {
        let with = |endpoint: &'static str| {
            let mut vars = S3_VARS.to_vec();
            vars[0] = ("BACKUP_S3_ENDPOINT", endpoint);
            cfg(&vars)
        };
        assert!(with("https://x.r2.cloudflarestorage.com").is_ok());
        assert!(with("http://127.0.0.1:9000").is_ok());
        assert!(with("http://localhost:9000").is_ok());
        assert!(with("http://[::1]:9000").is_ok());
        for bad in [
            "http://example.com",
            "ftp://x",
            "not a url",
            "https://user:hunter2pw@host.example.com",
            "https://justuser@host.example.com",
        ] {
            let err = format!("{:#}", with(bad).unwrap_err());
            assert!(err.contains("BACKUP_S3_ENDPOINT"), "{bad}: {err}");
            assert!(!err.contains("hunter2pw"), "{bad}: {err}");
        }
    }

    #[test]
    fn passphrase_min_12() {
        let err = cfg(&[("BACKUP_PASSPHRASE", "elevenchars")])
            .unwrap_err()
            .to_string();
        assert_eq!(err, "BACKUP_PASSPHRASE needs at least 12 characters");
        assert!(!err.contains("elevenchars"));
        let c = cfg(&[("BACKUP_PASSPHRASE", "twelve-chars")]).unwrap();
        assert_eq!(c.backup.passphrase.unwrap().expose(), b"twelve-chars");
        assert!(cfg(&[]).unwrap().backup.passphrase.is_none());
    }

    #[test]
    fn passphrase_is_not_trimmed() {
        let c = cfg(&[("BACKUP_PASSPHRASE", "  pass phrase 12  ")]).unwrap();
        assert_eq!(c.backup.passphrase.unwrap().expose(), b"  pass phrase 12  ");
        // 12 characters only counting the spaces still passes: no trimming.
        assert!(cfg(&[("BACKUP_PASSPHRASE", "    ab    ")]).is_err());
        assert!(
            cfg(&[("BACKUP_PASSPHRASE", "")])
                .unwrap()
                .backup
                .passphrase
                .is_none()
        );
    }

    #[test]
    fn google_needs_both() {
        let err = cfg(&[("GOOGLE_CLIENT_ID", "id")]).unwrap_err().to_string();
        assert!(err.contains("GOOGLE_CLIENT_SECRET"), "{err}");
        let err = cfg(&[("GOOGLE_CLIENT_SECRET", "g-secret-xyz987")])
            .unwrap_err()
            .to_string();
        assert!(err.contains("GOOGLE_CLIENT_ID"), "{err}");
        assert!(!err.contains("g-secret-xyz987"), "{err}");
        let c = cfg(&[("GOOGLE_CLIENT_ID", "id"), ("GOOGLE_CLIENT_SECRET", "sec")]).unwrap();
        let g = c.google.unwrap();
        assert_eq!(g.client_id, "id");
        assert_eq!(g.client_secret.expose(), b"sec");
        assert!(cfg(&[]).unwrap().google.is_none());
    }

    #[test]
    fn secrets_debug_redacted() {
        let mut vars = S3_VARS.to_vec();
        vars.extend([
            ("GOOGLE_CLIENT_ID", "client-id"),
            ("GOOGLE_CLIENT_SECRET", "google-secret-value"),
            ("BACKUP_PASSPHRASE", "passphrase-value-123"),
        ]);
        let c = cfg(&vars).unwrap();
        let text = format!("{:?} {:?}", c.google, c.backup);
        for secret in [
            "s3-secret-value",
            "google-secret-value",
            "passphrase-value-123",
        ] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(text.contains("Secret(**redacted**)"));
    }

    #[test]
    fn backup_dirs() {
        let c = cfg(&[("DATA_DIR", "/d")]).unwrap();
        assert_eq!(c.secrets_dir(), PathBuf::from("/d/secrets"));
        assert_eq!(c.backup_tmp_dir(), PathBuf::from("/d/tmp/backup"));
        assert_eq!(c.export_tmp_dir(), PathBuf::from("/d/tmp/export"));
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
