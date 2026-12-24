//! The theme store: the themes of the Featherpost project, listed in a signed
//! index on GitHub Pages and installed from Blog › Theme › Store.
//!
//! Nothing is requested until somebody who manages the blog opens the store,
//! and `THEME_STORE=off` switches it off. Every file is checked before use:
//! the index against the public keys built in here, pictures and zips
//! against the SHA-256 in the index. An install then goes through the checks
//! of an upload ([`themes::install_from_store`]).

mod index;

use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Semaphore};

pub use index::{Index, StoreTheme, StoreVersion, Text};

use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::themes::{self, InstalledTheme, ThemeParts};
use crate::services::users::User;
use crate::services::{ServiceError, access, http_client, staging};

/// Where the project publishes the store (featherpost/themes, `store.yml`).
const STORE_URL: &str = "https://featherpost.github.io/themes/store/v1/";
/// The Ed25519 public keys an index may be signed with. Normally one; a
/// planned change of key lists the old and the new until blogs have updated.
const STORE_KEYS: &[[u8; 32]] = &[[
    0xf3, 0x39, 0xdb, 0x8b, 0x9d, 0xf6, 0x34, 0x4c, 0xf8, 0xe4, 0x1d, 0x7e, 0x4b, 0x77, 0x4d, 0xf9,
    0x99, 0xcd, 0xc0, 0xbe, 0x4f, 0x3e, 0x8e, 0xda, 0xda, 0x45, 0x51, 0x32, 0xfa, 0xf2, 0xd7, 0x05,
]];

/// The index behind its signature, in one file: two files could come from
/// two publishes while GitHub's caches change over.
const INDEX_FILE: &str = "index.signed";
/// Largest index read, signature included (1 MiB).
const INDEX_MAX: usize = 1024 * 1024;
/// How long a verified index is used before it is asked for again.
const FRESH: Duration = Duration::from_secs(3600);
/// Time limits of one whole request: the index and pictures, and a zip.
const SMALL_TIMEOUT: Duration = Duration::from_secs(15);
const ZIP_TIMEOUT: Duration = Duration::from_secs(120);
/// The highest `sequence` seen (JSON number).
const SEQUENCE_SETTING: &str = "theme_store_sequence";

/// Why the store could not give what was asked. The text goes to the log;
/// the page shows [`StoreError::key`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// No answer, or an answer that is not the file.
    #[error("the theme store could not be reached: {0}")]
    Unreachable(String),
    /// A file that is not what the project published.
    #[error("the theme store's answer was refused: {0}")]
    Untrusted(&'static str),
}

impl StoreError {
    /// The catalog key of the message.
    pub fn key(&self) -> &'static str {
        match self {
            Self::Unreachable(_) => "error.store_unreachable",
            Self::Untrusted(_) => "error.store_untrusted",
        }
    }
}

/// The store's address and keys, and the index read last.
pub struct ThemeStore {
    base: String,
    keys: Vec<[u8; 32]>,
    agent: ureq::Agent,
    /// Held while the index is asked for, so one request serves everybody.
    cached: Mutex<Option<Cached>>,
    /// One zip is downloaded at a time, two pictures.
    zips: Semaphore,
    pictures: Semaphore,
}

struct Cached {
    index: Arc<Index>,
    at: Instant,
}

/// The index to show, and why it is not today's when it could not be read
/// again.
pub struct Listing {
    pub index: Arc<Index>,
    pub stale: Option<StoreError>,
}

impl ThemeStore {
    /// The project's store.
    pub fn featherpost() -> Self {
        Self::at(STORE_URL, STORE_KEYS.to_vec())
    }

    /// A store at `base` (ending in `/`) signed with one of `keys`; tests
    /// name a local server.
    pub fn at(base: &str, keys: Vec<[u8; 32]>) -> Self {
        let agent = ureq::Agent::config_builder()
            .tls_config(http_client::tls())
            .http_status_as_error(false)
            // The files live on one host: a redirect is not the store.
            .max_redirects(0)
            .user_agent(concat!("featherpost/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            base: base.to_string(),
            keys,
            agent,
            cached: Mutex::new(None),
            zips: Semaphore::new(1),
            pictures: Semaphore::new(2),
        }
    }

    /// The index: the one in memory for an hour, else (or with `refresh`) a
    /// new one. When that fails the old one is given with the reason.
    pub async fn listing(&self, db: &Db, refresh: bool) -> Result<Listing, ServiceError> {
        let mut cached = self.cached.lock().await;
        if let Some(c) = cached.as_ref()
            && !refresh
            && c.at.elapsed() < FRESH
        {
            return Ok(Listing {
                index: c.index.clone(),
                stale: None,
            });
        }
        match self.fetch_index(db).await? {
            Ok(index) => {
                let index = Arc::new(index);
                *cached = Some(Cached {
                    index: index.clone(),
                    at: Instant::now(),
                });
                Ok(Listing { index, stale: None })
            }
            Err(err) => {
                tracing::warn!(error = %err, "theme store: cannot read the index");
                match cached.as_ref() {
                    Some(c) => Ok(Listing {
                        index: c.index.clone(),
                        stale: Some(err),
                    }),
                    None => Err(refused(&err)),
                }
            }
        }
    }

    /// Read and verify the index. An older one than seen before is refused:
    /// it could bring back a version withdrawn since.
    async fn fetch_index(&self, db: &Db) -> Result<Result<Index, StoreError>, ServiceError> {
        let read = async {
            let bytes = self.get(INDEX_FILE, INDEX_MAX, SMALL_TIMEOUT).await?;
            Index::open(&bytes, &self.keys)
        };
        let index = match read.await {
            Ok(index) => index,
            Err(err) => return Ok(Err(err)),
        };
        let seen: u64 = repo::settings::get(&db.read, SEQUENCE_SETTING)
            .await?
            .unwrap_or(0);
        if index.sequence < seen {
            return Ok(Err(StoreError::Untrusted(
                "the index is older than one seen before",
            )));
        }
        if index.sequence > seen {
            repo::settings::set(&db.write, SEQUENCE_SETTING, &index.sequence).await?;
        }
        Ok(Ok(index))
    }

    /// The screenshot of the newest version of `name` and its SHA-256.
    pub async fn screenshot(&self, db: &Db, name: &str) -> Result<(Bytes, String), ServiceError> {
        let index = self.listing(db, false).await?.index;
        let version = index
            .theme(name)
            .and_then(StoreTheme::newest)
            .ok_or(ServiceError::NotFound)?;
        let _permit = self.pictures.acquire().await.map_err(anyhow::Error::from)?;
        let file = format!("{name}-{}.png", version.version);
        let bytes = self
            .get_checked(
                &file,
                version.screenshot_size,
                &version.screenshot_sha256,
                SMALL_TIMEOUT,
            )
            .await
            .map_err(|err| refused(&err))?;
        Ok((bytes, version.screenshot_sha256.clone()))
    }

    /// Install the newest version of `name` this server can run, inactive.
    pub async fn install(
        &self,
        parts: &ThemeParts<'_>,
        actor: &User,
        name: &str,
    ) -> Result<InstalledTheme, ServiceError> {
        access::require(actor, Perm::BlogManage)?;
        let index = self.listing(parts.db, false).await?.index;
        let version = index
            .theme(name)
            .and_then(StoreTheme::newest)
            .ok_or(ServiceError::NotFound)?;
        // Installed already: say so before downloading it again.
        if repo::themes::find(&parts.db.read, name, &version.version)
            .await?
            .is_some()
        {
            return Err(ServiceError::Refused {
                key: "error.store_installed",
                detail: Some(format!("{name} {}", version.version)),
            });
        }
        let _one = self.zips.acquire().await.map_err(anyhow::Error::from)?;
        let file = format!("{name}-{}.zip", version.version);
        let zip = self
            .get_checked(&file, version.size, &version.sha256, ZIP_TIMEOUT)
            .await
            .map_err(|err| {
                tracing::warn!(error = %err, file, "theme store: cannot download a theme");
                refused(&err)
            })?;
        let permit = staging::upload_permit_within(staging::UPLOAD_WAIT)
            .await
            .ok_or(ServiceError::Refused {
                key: "error.store_busy",
                detail: None,
            })?;
        themes::install_from_store(parts, actor, zip, (name, &version.version), permit).await
    }

    /// A file of exactly `size` bytes with this SHA-256.
    async fn get_checked(
        &self,
        file: &str,
        size: u64,
        sha256: &str,
        timeout: Duration,
    ) -> Result<Bytes, StoreError> {
        let size = usize::try_from(size).unwrap_or(0);
        let bytes = self.get(file, size, timeout).await?;
        let found: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if bytes.len() != size || found != sha256 {
            return Err(StoreError::Untrusted(
                "a file is not the one the index names",
            ));
        }
        Ok(bytes)
    }

    /// `GET` one file of the store, at most `limit` bytes.
    async fn get(&self, file: &str, limit: usize, timeout: Duration) -> Result<Bytes, StoreError> {
        let agent = self.agent.clone();
        let url = format!("{}{file}", self.base);
        tokio::task::spawn_blocking(move || get_blocking(&agent, &url, limit, timeout))
            .await
            .map_err(|_| StoreError::Unreachable("the request stopped unexpectedly".into()))?
    }
}

fn get_blocking(
    agent: &ureq::Agent,
    url: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Bytes, StoreError> {
    let unreachable = |err: String| StoreError::Unreachable(err);
    let response = agent
        .get(url)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(|err| unreachable(err.to_string()))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(unreachable(format!("HTTP {status}")));
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| unreachable(err.to_string()))?;
    if bytes.len() > limit {
        return Err(StoreError::Untrusted("a file is larger than announced"));
    }
    Ok(bytes.into())
}

fn refused(err: &StoreError) -> ServiceError {
    ServiceError::Refused {
        key: err.key(),
        detail: None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_error_key_has_a_message() {
        use crate::render::i18n::{Locale, translate};
        for key in [
            "error.store_unreachable",
            "error.store_untrusted",
            "error.store_installed",
            "error.store_busy",
            "error.store_mismatch",
        ] {
            for locale in [Locale::En, Locale::Vi] {
                assert!(translate(locale, key).is_some(), "{key} {locale:?}");
            }
        }
    }

    #[test]
    fn the_store_is_https_and_has_a_key() {
        assert!(super::STORE_URL.starts_with("https://") && super::STORE_URL.ends_with('/'));
        assert!(
            !super::STORE_KEYS.is_empty(),
            "no key: every index is refused"
        );
    }
}
