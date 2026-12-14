//! Backup destinations, encryption and the Google OAuth client.

use anyhow::bail;

use super::Secret;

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

/// Shortest accepted `BACKUP_PASSPHRASE`, in characters.
const MIN_PASSPHRASE_CHARS: usize = 12;

/// The Google OAuth client: both variables or neither. The error never
/// quotes a value.
pub(super) fn parse_google(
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

pub(super) fn parse_backup(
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

/// `https://` to any host, or `http://` only to a loopback host.
pub(super) fn https_or_loopback(url: &url::Url) -> bool {
    match url.scheme() {
        "https" => url.host_str().is_some_and(|h| !h.is_empty()),
        "http" => match url.host() {
            Some(url::Host::Domain(d)) => d == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

/// [`https_or_loopback`], without a user name or password. The error
/// never quotes the value.
fn parse_s3_endpoint(text: &str) -> anyhow::Result<url::Url> {
    let expected = "expected https://host, or http:// to localhost / 127.0.0.1 / [::1]";
    let url = url::Url::parse(text)
        .map_err(|_| anyhow::anyhow!("invalid BACKUP_S3_ENDPOINT ({expected})"))?;
    if !https_or_loopback(&url) || !url.username().is_empty() || url.password().is_some() {
        bail!("invalid BACKUP_S3_ENDPOINT ({expected}; no user name or password in it)");
    }
    Ok(url)
}
