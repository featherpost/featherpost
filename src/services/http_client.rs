//! The outgoing HTTP client the services share (Google sign-in, the Drive
//! connection, the backup destinations) and the loopback-host test of the
//! local Google redirect.

use std::sync::Arc;
use std::time::Duration;

/// TLS for every outgoing call: rustls with the ring provider (the one
/// lettre uses too) and webpki roots. ring has no post-quantum key exchange
/// (hence the deprecation); the alternative, aws-lc-rs, needs a C build and
/// a larger binary.
pub(crate) fn tls() -> ureq::tls::TlsConfig {
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(Arc::new(provider))
        .build()
}

/// The client of Google and the backup destinations: [`tls`], the spec's
/// timeouts, statuses returned rather than raised, and no redirect followed
/// (a wrong S3 region is reported; a Drive upload answers `308` mid-way).
pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(tls())
        .timeout_connect(Some(Duration::from_secs(30)))
        // Idle limits per read or write; no overall limit on a big upload.
        .timeout_per_read(Some(Duration::from_secs(120)))
        .timeout_per_write(Some(Duration::from_secs(120)))
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent(concat!("featherpost/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// `localhost`, `127.0.0.1` or `[::1]`, with or without a port.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let (name, port) = match host.strip_prefix("[::1]") {
        Some(rest) => ("[::1]", rest),
        None => host.split_once(":").unwrap_or((host, "")),
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .unwrap_or(port)
            .bytes()
            .all(|b| b.is_ascii_digit());
    port_ok && (name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "[::1]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_hosts_only() {
        for host in [
            "localhost",
            "localhost:3000",
            "LOCALHOST",
            "127.0.0.1",
            "127.0.0.1:8080",
            "[::1]",
            "[::1]:8080",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "blog.example.com",
            "localhost.evil.com",
            "localhost:80x",
            "[::1]evil",
            "127.0.0.2",
            "",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }
}
