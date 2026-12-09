//! Business rules, transactions and permission checks.

pub mod settings;

/// Error returned by every service; handlers map it to a response.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("not found")]
    NotFound,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}
