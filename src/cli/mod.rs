//! The `fpost` subcommands that need more than a few lines, and the log
//! setup they share. Part of the binary only: `main.rs` declares this
//! module, `lib.rs` does not.

pub(crate) mod create_admin;
pub(crate) mod logging;
pub(crate) mod restore;
pub(crate) mod serve;
