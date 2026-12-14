//! `fpostctl`: deploy and operate a Featherpost server with Docker Compose.

pub mod cli;
pub mod envfile;
pub mod error;
pub mod release;
pub mod runner;
pub mod state;
pub mod templates;
pub mod types;
pub mod ui;

/// The version of the crate and of the `fpostctl` binary.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
