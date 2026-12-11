//! Backups: the parts the rest of the app calls (the change counter and the
//! run history upkeep).

pub mod crypt;
pub mod manifest;
pub mod pack;
pub mod remote;

use crate::db::Db;
use crate::repo;

/// Why a backup step failed. [`BackupError::code`] is the stable word stored
/// in the run history and shown in the admin; `Display` never holds a secret.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("the disk is full")]
    DiskFull,
    #[error("wrong or missing passphrase")]
    Passphrase,
    #[error("network error")]
    Network,
    #[error("Google Drive refused the saved login")]
    DriveUnauthorized,
    #[error("Google Drive is out of space")]
    DriveQuota,
    #[error("the S3 store denied access")]
    S3Denied,
    #[error("not found in the S3 store")]
    S3NotFound,
    #[error("a pack the backup needs is missing")]
    PackMissing,
    #[error("no backup place is set up")]
    NotConfigured,
    #[error("another backup is running")]
    Busy,
    /// The remote said no; the text has been through `redact`.
    #[error("remote error: {0}")]
    Remote(String),
    #[error("file error: {0}")]
    Io(String),
    /// `PRAGMA integrity_check` (or a hash) did not pass.
    #[error("integrity check failed: {0}")]
    Integrity(String),
}

impl BackupError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::DiskFull => "disk_full",
            Self::Passphrase => "passphrase",
            Self::Network => "network",
            Self::DriveUnauthorized => "drive_unauthorized",
            Self::DriveQuota => "drive_quota",
            Self::S3Denied => "s3_denied",
            Self::S3NotFound => "s3_not_found",
            Self::PackMissing => "pack_missing",
            Self::NotConfigured => "not_configured",
            Self::Busy => "busy",
            Self::Remote(_) => "remote",
            Self::Io(_) => "io",
            Self::Integrity(_) => "integrity",
        }
    }

    /// A `remote` error with every secret removed from `text`.
    pub fn remote(text: &str, secrets: &[&str]) -> Self {
        Self::Remote(crate::services::senders::redact(text, secrets))
    }
}

impl From<std::io::Error> for BackupError {
    fn from(err: std::io::Error) -> Self {
        if err.kind() == std::io::ErrorKind::StorageFull {
            Self::DiskFull
        } else {
            // The OS message only: `io::Error` text never holds a path or
            // a passphrase.
            Self::Io(err.to_string())
        }
    }
}

/// How long finished backup runs are kept.
pub const RUNS_KEEP: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 90);

/// Count a change the content triggers cannot see, such as files removed
/// without a row change.
pub async fn note_change(db: &Db) -> anyhow::Result<()> {
    repo::backups::bump_content(&db.write).await
}

/// Delete the backup runs older than [`RUNS_KEEP`]; returns how many.
pub async fn purge_old_runs(db: &Db, now: jiff::Timestamp) -> anyhow::Result<u64> {
    repo::backups::purge_runs_before(&db.write, &crate::db::timestamp(now - RUNS_KEEP)).await
}
