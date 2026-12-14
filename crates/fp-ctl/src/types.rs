//! Small enums shared by the commands.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// The release channel an update follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Rc,
}

/// One origin for the blog and the admin, or two.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum DeployMode {
    Split,
    Single,
}

/// The reverse proxy `init` sets up.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Proxy {
    Caddy,
    None,
}
