//! Business rules, transactions and permission checks.

pub mod archive;
pub mod auth;
pub mod dashboard;
pub mod html_posts;
pub mod images;
pub mod import;
pub mod media;
pub mod posts;
pub mod search;
pub mod settings;
pub mod site_images;
pub mod slugs;
pub mod staging;
pub mod tags;
pub mod themes;
pub mod users;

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
    /// v0.1 has one administrator; the value is the existing account's name.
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
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<archive::ArchiveError> for ServiceError {
    /// An unsafe or oversized zip is refused with its catalog key; the
    /// offending path, if any, fills `{detail}`.
    fn from(err: archive::ArchiveError) -> Self {
        Self::Refused {
            key: err.key(),
            detail: err.path().map(str::to_string),
        }
    }
}

/// Clears the public page cache after a change to what the site renders.
/// Implemented by the page cache in `app.rs` (services may not use it).
pub trait ClearPages: Send + Sync {
    fn clear_pages(&self);
}
