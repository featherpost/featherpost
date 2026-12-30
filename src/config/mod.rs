//! Runtime configuration, read from environment variables.

mod backup;
mod dirs;
mod env;
mod heartbeat;
mod proxies;
mod sites;
mod smtp;
#[cfg(test)]
mod tests;

pub use backup::{BackupConfig, GoogleClient, S3Config};
pub use env::{
    Config, DEFAULT_MEDIA_DECODE_BUDGET_MIB, FILE_SECRETS, MEDIA_DECODE_BUDGET_MIB_RANGE,
};
pub use heartbeat::HeartbeatConfig;
pub use proxies::TrustedProxies;
pub use sites::{DeployMode, PORTFOLIO_PATH, Site, normalize_host};
pub use smtp::{SmtpSecurity, SmtpUrl};

/// A secret value whose `Debug` output never shows it.
#[derive(Clone)]
pub struct Secret(Vec<u8>);

impl Secret {
    /// Wrap secret bytes (tests and callers that build a config by hand).
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    /// The secret bytes. Never log them.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(**redacted**)")
    }
}
