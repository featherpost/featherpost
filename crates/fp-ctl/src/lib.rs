//! `fpostctl`: deploy and operate a Featherpost server with Docker Compose.

pub mod cli;
pub mod error;
pub mod types;

/// The version of the crate and of the `fpostctl` binary.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
