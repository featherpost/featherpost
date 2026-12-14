//! Why a backup step failed, as the stable code the run history stores.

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
    /// An export whose download was stopped or stalled.
    #[error("the download was cancelled")]
    Cancelled,
    /// The remote said no; the text has been through `redact`.
    #[error("remote error: {0}")]
    Remote(String),
    #[error("file error: {0}")]
    Io(String),
    /// `PRAGMA integrity_check` (or a hash) did not pass.
    #[error("integrity check failed: {0}")]
    Integrity(String),
    /// The acting user may not do this; shown as the admin 404 page.
    #[error("not found")]
    NotFound,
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
            Self::Cancelled => "cancelled",
            Self::Remote(_) => "remote",
            Self::Io(_) => "io",
            Self::Integrity(_) => "integrity",
            Self::NotFound => "not_found",
        }
    }

    /// A `remote` error with every secret removed from `text`.
    pub fn remote(text: &str, secrets: &[&str]) -> Self {
        Self::Remote(crate::services::senders::redact(text, secrets))
    }
}

/// Every code [`BackupError::code`] returns; each has a
/// `backup.error.<code>` catalog text.
pub const ERROR_CODES: [&str; 15] = [
    "disk_full",
    "passphrase",
    "network",
    "drive_unauthorized",
    "drive_quota",
    "s3_denied",
    "s3_not_found",
    "pack_missing",
    "not_configured",
    "busy",
    "cancelled",
    "remote",
    "io",
    "integrity",
    "not_found",
];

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_code_is_listed() {
        let all = [
            BackupError::DiskFull,
            BackupError::Passphrase,
            BackupError::Network,
            BackupError::DriveUnauthorized,
            BackupError::DriveQuota,
            BackupError::S3Denied,
            BackupError::S3NotFound,
            BackupError::PackMissing,
            BackupError::NotConfigured,
            BackupError::Busy,
            BackupError::Cancelled,
            BackupError::Remote(String::new()),
            BackupError::Io(String::new()),
            BackupError::Integrity(String::new()),
            BackupError::NotFound,
        ];
        let codes: Vec<&str> = all.iter().map(BackupError::code).collect();
        assert_eq!(codes, ERROR_CODES);
    }
}
