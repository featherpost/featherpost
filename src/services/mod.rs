//! Business rules, transactions and permission checks.

use fp_theme::archive::ArchiveError;

pub mod about;
pub mod access;
pub mod accounts;
pub mod alerts;
pub mod audit;
pub mod auth;
pub mod backup;
pub mod backup_error;
pub mod cleanup;
pub mod dashboard;
pub mod digest;
pub mod fonts;
pub mod google;
pub(crate) mod health;
pub mod heartbeat;
pub mod html_posts;
pub(crate) mod http_client;
pub mod image_clean;
pub mod images;
pub mod import;
pub mod library;
pub mod media;
pub(crate) mod media_html;
pub mod metrics;
pub mod notifications;
pub mod part_file;
pub mod portfolio;
pub mod posts;
pub mod remote;
pub mod search;
pub mod senders;
pub mod settings;
pub mod site_images;
pub mod site_reset;
pub mod slugs;
pub mod staging;
pub mod storage;
pub mod tags;
pub mod theme_store;
pub mod themes;
pub mod updates;
pub mod user_identities;
pub mod users;
pub mod variants;
pub mod views;

/// Run `work` to its end on its own task: a client that goes away drops
/// the caller, not the change.
pub(crate) async fn detached<T: Send + 'static>(
    work: impl std::future::Future<Output = Result<T, ServiceError>> + Send + 'static,
) -> Result<T, ServiceError> {
    tokio::spawn(work)
        .await
        .map_err(|err| ServiceError::Internal(err.into()))?
}

/// Error returned by every service; handlers map it to a response.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("not found")]
    NotFound,
    #[error("invalid credentials")]
    InvalidCredentials,
    #[error("password refused: {0:?}")]
    Password(crate::security::passwords::PasswordProblem),
    #[error("passwords do not match")]
    PasswordMismatch,
    #[error("already set up")]
    AlreadySetUp,
    /// The CLI does not add a second account (people join through invite
    /// links); the value is the oldest account's name.
    #[error("another administrator exists: {0}")]
    OtherAdminExists(String),
    /// Invalid input; the value is the catalog key of the message to show.
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    /// The change does not fit the current state; the value is a stable
    /// code (`slug_taken`, `in_trash`, `not_in_trash`, `wrong_status`).
    #[error("conflict: {0}")]
    Conflict(&'static str),
    /// An upload or a theme operation was refused: a theme upload,
    /// activation, deletion or options form, an HTML post upload. `key` is
    /// the admin catalog key of the message; `detail`, when present, fills
    /// its `{detail}` placeholder (a file path and reason such as
    /// `templates/post.html: …`, a theme name, an option key).
    #[error("refused: {key} {detail:?}")]
    Refused {
        key: &'static str,
        detail: Option<String>,
    },
    /// The data disk is at the blocked level: uploads are refused.
    /// `percent` is the used share shown in the message.
    #[error("disk full: {percent}%")]
    DiskFull { percent: u8 },
    /// A backup is running: a cleanup cannot start now (they take turns).
    #[error("a backup is running")]
    BackupRunning,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

/// The admin catalog key of an archive error. The theme library reports
/// codes without the `error.` prefix; this is the one place that maps them,
/// and the `match` breaks the build when the library adds a variant.
pub(crate) fn archive_key(err: &ArchiveError) -> &'static str {
    match err {
        ArchiveError::NotZip => "error.zip_not_zip",
        ArchiveError::TooManyEntries => "error.zip_too_many",
        ArchiveError::TooLarge => "error.zip_too_large",
        ArchiveError::Ratio(_) => "error.zip_ratio",
        ArchiveError::UnsafePath(_) => "error.zip_unsafe_path",
        ArchiveError::Link(_) => "error.zip_link",
        ArchiveError::Duplicate(_) => "error.zip_duplicate",
        ArchiveError::FileFolder(_) => "error.zip_file_folder",
    }
}

impl From<ArchiveError> for ServiceError {
    /// An unsafe or oversized zip is refused with its catalog key; the
    /// offending path, if any, fills `{detail}`.
    fn from(err: ArchiveError) -> Self {
        Self::Refused {
            key: archive_key(&err),
            detail: err.path().map(str::to_string),
        }
    }
}

impl From<staging::ImageWorkBusy> for ServiceError {
    /// An image could not be handled now: a refusal with its own message
    /// (`error.image_busy`), shown as "try again in a moment".
    fn from(_: staging::ImageWorkBusy) -> Self {
        Self::Refused {
            key: IMAGE_BUSY_KEY,
            detail: None,
        }
    }
}

/// The admin catalog key shown when an upload is refused because the disk
/// is full (`{percent}` is filled from [`ServiceError::DiskFull`]).
pub const DISK_FULL_KEY: &str = "error.disk_full";

/// The admin catalog key shown when the image work slot stayed busy.
pub const IMAGE_BUSY_KEY: &str = "error.image_busy";

/// Clears the public page cache after a change to what the site renders.
/// Implemented by the page cache in `app.rs` (services may not use it).
pub trait ClearPages: Send + Sync {
    fn clear_pages(&self);
}
