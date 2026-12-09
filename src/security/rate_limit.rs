//! In-memory sign-in rate limiter: per client IP and per email.
//!
//! Failures 1-4 are free. From the 5th failure a key is locked for 1, 2, 4
//! and 8 minutes, then 15 minutes for every later failure.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const FREE_FAILURES: u32 = 4;
const MAX_LOCK: Duration = Duration::from_secs(15 * 60);
const FORGET_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Default)]
struct Entry {
    failures: u32,
    locked_until: Option<Instant>,
    last_failure: Option<Instant>,
}

/// Counts sign-in failures per key and locks keys that fail too often.
#[derive(Default)]
pub struct RateLimiter {
    entries: Mutex<HashMap<String, Entry>>,
}

impl RateLimiter {
    /// `Err(remaining)` when any of `keys` is locked at `now`.
    pub fn check(&self, keys: &[String], now: Instant) -> Result<(), Duration> {
        let entries = self.lock();
        let remaining = keys
            .iter()
            .filter_map(|k| entries.get(k)?.locked_until)
            .filter(|until| *until > now)
            .map(|until| until - now)
            .max();
        remaining.map_or(Ok(()), Err)
    }

    /// Record a failed attempt for every key.
    pub fn fail(&self, keys: &[String], now: Instant) {
        let mut entries = self.lock();
        entries.retain(|_, e| {
            e.locked_until.is_some_and(|u| u > now)
                || e.last_failure
                    .is_some_and(|t| now.duration_since(t) < FORGET_AFTER)
        });
        for key in keys {
            let entry = entries.entry(key.clone()).or_default();
            entry.failures += 1;
            entry.last_failure = Some(now);
            if entry.failures > FREE_FAILURES {
                let exponent = (entry.failures - FREE_FAILURES - 1).min(4);
                let lock = Duration::from_secs(60 * (1_u64 << exponent)).min(MAX_LOCK);
                entry.locked_until = Some(now + lock);
            }
        }
    }

    /// Forget the failures of every key after a successful sign-in.
    pub fn succeed(&self, keys: &[String]) {
        let mut entries = self.lock();
        for key in keys {
            entries.remove(key);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        // A panic while holding the lock leaves plain counters behind; keep using them.
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The rate-limit keys of one sign-in attempt.
pub fn login_keys(ip: IpAddr, email: &str) -> Vec<String> {
    vec![
        format!("ip:{ip}"),
        format!("email:{}", email.trim().to_lowercase()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    const IP: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));

    fn fail_n(limiter: &RateLimiter, keys: &[String], n: u32, now: Instant) {
        for _ in 0..n {
            limiter.fail(keys, now);
        }
    }

    #[test]
    fn four_failures_do_not_lock() {
        let limiter = RateLimiter::default();
        let keys = login_keys(IP, "a@b.test");
        let now = Instant::now();
        fail_n(&limiter, &keys, 4, now);
        assert!(limiter.check(&keys, now).is_ok());
    }

    #[test]
    fn fifth_failure_locks_one_minute() {
        let limiter = RateLimiter::default();
        let keys = login_keys(IP, "a@b.test");
        let now = Instant::now();
        fail_n(&limiter, &keys, 5, now);
        assert!(limiter.check(&keys, now + Duration::from_secs(59)).is_err());
        assert!(limiter.check(&keys, now + Duration::from_secs(61)).is_ok());
    }

    #[test]
    fn backoff_doubles_then_caps() {
        let limiter = RateLimiter::default();
        let keys = vec!["email:x".to_string()];
        let now = Instant::now();
        fail_n(&limiter, &keys, 5, now);
        for (failure, minutes) in [
            (6, 2),
            (7, 4),
            (8, 8),
            (9, 15),
            (10, 15),
            (11, 15),
            (12, 15),
        ] {
            limiter.fail(&keys, now);
            let left = limiter.check(&keys, now).unwrap_err();
            assert_eq!(left, Duration::from_secs(minutes * 60), "failure {failure}");
        }
    }

    #[test]
    fn success_clears() {
        let limiter = RateLimiter::default();
        let keys = login_keys(IP, "a@b.test");
        let now = Instant::now();
        fail_n(&limiter, &keys, 5, now);
        limiter.succeed(&keys);
        assert!(limiter.check(&keys, now).is_ok());
    }

    #[test]
    fn ip_key_locks_across_emails() {
        let limiter = RateLimiter::default();
        let now = Instant::now();
        for i in 0..5 {
            limiter.fail(&login_keys(IP, &format!("u{i}@b.test")), now);
        }
        assert!(limiter.check(&login_keys(IP, "other@b.test"), now).is_err());
    }

    #[test]
    fn keys_normalise_email() {
        assert_eq!(
            login_keys(IP, "  A@B.Test "),
            vec!["ip:203.0.113.9".to_string(), "email:a@b.test".to_string()]
        );
    }
}
