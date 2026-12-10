//! Business rules, transactions and permission checks.

pub mod archive;
pub mod auth;
pub mod dashboard;
pub mod posts;
pub mod search;
pub mod settings;
pub mod site_images;
pub mod slugs;
pub mod tags;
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
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}
