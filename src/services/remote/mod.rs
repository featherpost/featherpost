//! Backup destinations: one blocking trait the runner, the check and the
//! restore call (on `spawn_blocking`), and the retry rule they share.

pub mod archive;
pub mod drive;
pub mod s3;
pub mod sigv4;
// A canned HTTP server: the clients' unit tests and the admin's HTTP
// tests (`tests/*.rs` debug builds); not compiled into release builds.
#[cfg(any(test, debug_assertions))]
#[doc(hidden)]
pub mod stub;

#[cfg(any(test, debug_assertions))]
#[doc(hidden)]
pub mod test_support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::services::backup::BackupError;

/// One object at the destination. `name` is relative to the backup root
/// (the S3 prefix or the Drive folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    pub size: u64,
    /// The Drive file id; `None` for S3.
    pub id: Option<String>,
}

/// A backup destination. Every call blocks.
pub trait Remote: Send + Sync {
    /// `"drive"` or `"s3"`.
    fn kind(&self) -> &'static str;
    /// Where the backups go, as a text that changes when they would land
    /// elsewhere: the Drive folder id; the S3 endpoint, bucket and prefix.
    /// Never holds a secret. A change starts a new chain.
    fn place(&self) -> String;
    /// Upload `file` (`size` bytes, SHA-256 `sha256`) as `name`; returns the
    /// remote id where the destination has one.
    fn put(
        &self,
        name: &str,
        file: &Path,
        size: u64,
        sha256: &str,
    ) -> Result<Option<String>, BackupError>;
    /// Download `name` (or the object `id`) into the file `to`, which is
    /// replaced; on error it is removed, so callers pass a fresh temporary
    /// path. A missing object is [`BackupError::PackMissing`].
    fn get(&self, name: &str, id: Option<&str>, to: &Path) -> Result<(), BackupError>;
    /// Download `name` (or the object `id`) and return its size and SHA-256
    /// (lowercase hex), keeping nothing: the bytes are hashed as they
    /// arrive. A missing object is [`BackupError::PackMissing`].
    fn get_hashed(&self, name: &str, id: Option<&str>) -> Result<(u64, String), BackupError>;
    /// Every object whose name starts with `prefix`.
    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, BackupError>;
    /// Delete permanently; an object already gone is fine.
    fn delete(&self, name: &str, id: Option<&str>) -> Result<(), BackupError>;
}

/// The waits between attempts: 3 retries after the first try.
pub const BACKOFF: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(8),
    Duration::from_secs(30),
];

/// Run `f`, retrying [`BackupError::Network`] (transport errors, 429 and
/// 5xx all map to it) after the [`BACKOFF`] waits.
pub fn with_retry<T>(f: impl FnMut() -> Result<T, BackupError>) -> Result<T, BackupError> {
    retry_with(&std::thread::sleep, f)
}

/// [`with_retry`] with the waiting done by `sleep` (instant in tests).
pub fn retry_with<T>(
    sleep: &dyn Fn(Duration),
    mut f: impl FnMut() -> Result<T, BackupError>,
) -> Result<T, BackupError> {
    for wait in BACKOFF {
        match f() {
            Err(BackupError::Network) => {
                tracing::warn!(
                    wait_secs = wait.as_secs(),
                    "backup remote call failed, retrying"
                );
                sleep(wait);
            }
            other => return other,
        }
    }
    f()
}

/// The HTTP client of the destinations: rustls with the ring provider and
/// webpki roots (as for the alert senders; no aws-lc), the spec's timeouts,
/// statuses returned rather than raised, and no redirect followed (a wrong
/// S3 region is reported; a Drive upload answers `308` mid-way).
pub(crate) fn agent() -> ureq::Agent {
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(Arc::new(provider))
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(30)))
        // Idle limits per read or write; no overall limit on a big upload.
        .timeout_per_read(Some(Duration::from_secs(120)))
        .timeout_per_write(Some(Duration::from_secs(120)))
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent(concat!("featherpost/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// A ureq failure of a call to `service`: `network` (retried) for
/// connection, timeout and broken streams; `remote` (not retried) for the
/// rest, such as an oversized or non-UTF-8 body. ureq errors never hold a
/// request header or body, so no secret.
pub(super) fn transport(service: &str, err: ureq::Error) -> BackupError {
    let network = match &err {
        ureq::Error::Io(io) => io.kind() != std::io::ErrorKind::InvalidData,
        ureq::Error::Timeout(_)
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Protocol(_)
        | ureq::Error::BodyStalled => true,
        _ => false,
    };
    tracing::warn!(error = %err, network, "{service} request failed");
    if network {
        BackupError::Network
    } else {
        BackupError::Remote(format!("{service} client error: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::test_support::FsRemote;
    use super::*;

    #[test]
    fn retry_stops_on_non_transient() {
        let calls = RefCell::new(0);
        let waits = RefCell::new(Vec::new());
        let result: Result<(), _> = retry_with(&|d| waits.borrow_mut().push(d), || {
            *calls.borrow_mut() += 1;
            Err(BackupError::S3Denied)
        });
        assert_eq!(result.unwrap_err().code(), "s3_denied");
        assert_eq!(*calls.borrow(), 1);
        assert!(waits.borrow().is_empty());
    }

    #[test]
    fn retry_waits_2_8_30_then_gives_up() {
        let calls = RefCell::new(0);
        let waits = RefCell::new(Vec::new());
        let result: Result<(), _> = retry_with(&|d| waits.borrow_mut().push(d), || {
            *calls.borrow_mut() += 1;
            Err(BackupError::Network)
        });
        assert_eq!(result.unwrap_err().code(), "network");
        assert_eq!(*calls.borrow(), 4);
        assert_eq!(*waits.borrow(), BACKOFF.to_vec());
    }

    #[test]
    fn retry_returns_first_success() {
        let calls = RefCell::new(0);
        let result = retry_with(&|_| {}, || {
            *calls.borrow_mut() += 1;
            if *calls.borrow() < 3 {
                Err(BackupError::Network)
            } else {
                Ok(7)
            }
        });
        assert_eq!(result.unwrap(), 7);
        assert_eq!(*calls.borrow(), 3);
    }

    #[test]
    fn fs_remote_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let remote = FsRemote::new(dir.path().join("remote"));
        let src = dir.path().join("src");
        std::fs::write(&src, b"hello pack").unwrap();

        assert_eq!(remote.kind(), "fs");
        remote.put("packs/a.tar", &src, 10, "sha").unwrap();
        remote.put("snapshots/b.db", &src, 10, "sha").unwrap();
        assert_eq!(
            remote.list("packs/").unwrap(),
            vec![RemoteEntry {
                name: "packs/a.tar".into(),
                size: 10,
                id: None
            }]
        );
        assert_eq!(remote.list("").unwrap().len(), 2);

        let back = dir.path().join("back");
        remote.get("packs/a.tar", None, &back).unwrap();
        assert_eq!(std::fs::read(&back).unwrap(), b"hello pack");

        remote.delete("packs/a.tar", None).unwrap();
        remote.delete("packs/a.tar", None).unwrap(); // gone is fine
        assert!(remote.list("packs/").unwrap().is_empty());
        assert_eq!(
            remote.get("packs/a.tar", None, &back).unwrap_err().code(),
            "pack_missing"
        );
        assert_eq!(
            remote.put("y", &src, 11, "sha").unwrap_err().code(),
            "integrity"
        );

        *remote.fail_on.lock().unwrap() = Some(("put".into(), BackupError::Network));
        assert_eq!(
            remote.put("x", &src, 10, "sha").unwrap_err().code(),
            "network"
        );
        remote.put("x", &src, 10, "sha").unwrap(); // one failure only
        assert_eq!(
            *remote.calls.lock().unwrap(),
            vec![
                "put packs/a.tar",
                "put snapshots/b.db",
                "list packs/",
                "list ",
                "get packs/a.tar",
                "delete packs/a.tar",
                "delete packs/a.tar",
                "list packs/",
                "get packs/a.tar",
                "put y",
                "put x",
                "put x",
            ]
        );
    }
}
