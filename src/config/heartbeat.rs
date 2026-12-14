//! The heartbeat ("dead man's switch"): `HEARTBEAT_URL` and
//! `HEARTBEAT_INTERVAL_MINUTES`.

use std::time::Duration;

use anyhow::bail;

use super::Secret;
use super::backup::https_or_loopback;

/// Default of `HEARTBEAT_INTERVAL_MINUTES`.
const DEFAULT_HEARTBEAT_MINUTES: u64 = 5;

/// Accepted values of `HEARTBEAT_INTERVAL_MINUTES`.
const HEARTBEAT_MINUTES_RANGE: std::ops::RangeInclusive<u64> = 1..=60;

/// Where the server says it is alive, and how often.
#[derive(Debug, Clone)]
pub struct HeartbeatConfig {
    /// The check's ping URL. It is a secret: anyone holding it can keep
    /// the check green.
    pub url: Secret,
    /// Time between two beats.
    pub every: Duration,
}

/// Read the heartbeat settings. The interval needs the URL; the errors
/// never quote the URL.
pub(super) fn parse_heartbeat(
    non_empty: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<HeartbeatConfig>> {
    let minutes = match non_empty("HEARTBEAT_INTERVAL_MINUTES") {
        None => None,
        Some(v) => match v.parse::<u64>() {
            Ok(minutes) if HEARTBEAT_MINUTES_RANGE.contains(&minutes) => Some(minutes),
            _ => bail!(
                "invalid HEARTBEAT_INTERVAL_MINUTES {v:?} (expected a whole number of minutes \
                 from {} to {})",
                HEARTBEAT_MINUTES_RANGE.start(),
                HEARTBEAT_MINUTES_RANGE.end()
            ),
        },
    };
    let Some(url) = non_empty("HEARTBEAT_URL") else {
        if minutes.is_some() {
            bail!("HEARTBEAT_INTERVAL_MINUTES needs HEARTBEAT_URL");
        }
        return Ok(None);
    };
    let ok = url::Url::parse(&url).is_ok_and(|parsed| {
        https_or_loopback(&parsed)
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none()
    });
    if !ok {
        bail!(
            "invalid HEARTBEAT_URL (expected https://host/path, or http:// to localhost / \
             127.0.0.1 / [::1]; no user name, password, query or fragment)"
        );
    }
    Ok(Some(HeartbeatConfig {
        url: Secret::new(url),
        every: Duration::from_secs(60 * minutes.unwrap_or(DEFAULT_HEARTBEAT_MINUTES)),
    }))
}
