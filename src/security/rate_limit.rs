//! In-memory sign-in rate limiter: per client IP and per account name.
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
/// Upper bound on remembered keys; the oldest are dropped beyond it.
const MAX_ENTRIES: usize = 10_000;

#[derive(Default)]
struct Entry {
    failures: u32,
    locked_until: Option<Instant>,
    last_failure: Option<Instant>,
}

/// Counts sign-in failures per key and locks keys that fail too often.
#[derive(Default)]
pub struct RateLimiter {
    entries: Mutex<Entries>,
}

impl RateLimiter {
    /// `Err(remaining)` when any of `keys` is locked at `now`.
    pub fn check(&self, keys: &[String], now: Instant) -> Result<(), Duration> {
        locked_for(&self.lock(), keys, now).map_or(Ok(()), Err)
    }

    /// Start a sign-in attempt: `Err(remaining)` when any key is locked;
    /// otherwise the attempt is counted as a failure right away, so parallel
    /// attempts cannot all pass the check. [`RateLimiter::succeed`] clears it
    /// with every earlier failure; [`RateLimiter::withdraw`] takes back only it.
    pub fn attempt(&self, keys: &[String], now: Instant) -> Result<(), Duration> {
        let mut entries = self.lock();
        if let Some(remaining) = locked_for(&entries, keys, now) {
            return Err(remaining);
        }
        record_failure(&mut entries, keys, now);
        Ok(())
    }

    /// Allow an action under `key` at most once per `period`:
    /// `Err(remaining)` while the last allowed one is younger than that;
    /// otherwise the key is locked for `period` from `now`.
    pub fn once_per(&self, key: &str, period: Duration, now: Instant) -> Result<(), Duration> {
        let mut entries = self.lock();
        let key = key.to_string();
        if let Some(remaining) = locked_for(&entries, std::slice::from_ref(&key), now) {
            return Err(remaining);
        }
        let entry = entries.entry(key).or_default();
        entry.locked_until = Some(now + period);
        entry.last_failure = Some(now);
        Ok(())
    }

    /// Record a failed attempt for every key.
    pub fn fail(&self, keys: &[String], now: Instant) {
        record_failure(&mut self.lock(), keys, now);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().len()
    }

    /// Take back the failure that [`RateLimiter::attempt`] counted for an
    /// attempt that then worked, keeping every earlier failure. For actions
    /// that share the sign-in keys without being a sign-in (an invite or a
    /// reset link): working there must not wipe failed sign-ins.
    pub fn withdraw(&self, keys: &[String]) {
        let mut entries = self.lock();
        for key in keys {
            let Some(entry) = entries.get_mut(key) else {
                continue;
            };
            entry.failures = entry.failures.saturating_sub(1);
            if entry.failures <= FREE_FAILURES {
                // The attempt passed while unlocked, so any lock now was set
                // by a counted failure that no longer reaches the threshold.
                entry.locked_until = None;
            }
            if entry.failures == 0 {
                entries.remove(key);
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

    fn lock(&self) -> std::sync::MutexGuard<'_, Entries> {
        // A panic while holding the lock leaves plain counters behind; keep using them.
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

type Entries = HashMap<String, Entry>;

fn locked_for(entries: &Entries, keys: &[String], now: Instant) -> Option<Duration> {
    keys.iter()
        .filter_map(|k| entries.get(k)?.locked_until)
        .filter(|until| *until > now)
        .map(|until| until - now)
        .max()
}

fn record_failure(entries: &mut Entries, keys: &[String], now: Instant) {
    let live = |e: &Entry| {
        e.locked_until.is_some_and(|u| u > now)
            || e.last_failure
                .is_some_and(|t| now.duration_since(t) < FORGET_AFTER)
    };
    if entries.len() + keys.len() > MAX_ENTRIES {
        entries.retain(|_, e| live(e));
    }
    if entries.len() + keys.len() > MAX_ENTRIES {
        // Still full of live keys: drop the oldest failures.
        let mut by_age: Vec<(Option<Instant>, String)> = entries
            .iter()
            .map(|(k, e)| (e.last_failure, k.clone()))
            .collect();
        by_age.sort();
        // Evict a tenth at once so a full map is not re-sorted on every failure.
        let excess = (entries.len() + keys.len() - MAX_ENTRIES).max(MAX_ENTRIES / 10);
        for (_, key) in by_age.into_iter().take(excess) {
            entries.remove(&key);
        }
    }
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

/// The rate-limit keys of one sign-in attempt.
///
/// IPv6 clients are grouped by their /64 (one home or one server usually
/// owns a whole /64). The account name is hashed so a key never exceeds ~70 bytes.
pub fn login_keys(ip: IpAddr, username: &str) -> Vec<String> {
    let name = crate::security::tokens::sha256_hex(&username.trim().to_lowercase());
    vec![ip_key(ip), format!("name:{name}")]
}

/// The key of a client IP alone (an IPv6 client by its /64), the one the
/// public invite and reset pages count under.
pub fn ip_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => format!("ip:{v4}"),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("ip6:{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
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
        let keys = vec!["name:x".to_string()];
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
    fn ip_key_locks_across_usernames() {
        let limiter = RateLimiter::default();
        let now = Instant::now();
        for i in 0..5 {
            limiter.fail(&login_keys(IP, &format!("u{i}@b.test")), now);
        }
        assert!(limiter.check(&login_keys(IP, "other@b.test"), now).is_err());
    }

    #[test]
    fn keys_normalise_username() {
        assert_eq!(login_keys(IP, "  A@B.Test "), login_keys(IP, "a@b.test"));
        assert_eq!(login_keys(IP, "a@b.test")[0], "ip:203.0.113.9");
        assert_ne!(login_keys(IP, "a@b.test"), login_keys(IP, "c@b.test"));
    }

    #[test]
    fn keys_have_bounded_size() {
        let long = "x".repeat(64 * 1024);
        assert!(login_keys(IP, &long).iter().all(|k| k.len() <= 80));
    }

    #[test]
    fn ipv6_keys_cover_the_slash_64() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:bbbb::9".parse().unwrap();
        let c: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(login_keys(a, "e")[0], login_keys(b, "e")[0]);
        assert_ne!(login_keys(a, "e")[0], login_keys(c, "e")[0]);
    }

    #[test]
    fn entry_count_is_capped() {
        let limiter = RateLimiter::default();
        let now = Instant::now();
        for i in 0..(MAX_ENTRIES + 500) {
            limiter.fail(&[format!("k{i}")], now);
        }
        assert!(limiter.len() <= MAX_ENTRIES);
    }

    #[test]
    fn once_per_allows_one_call_per_period() {
        let limiter = RateLimiter::default();
        let period = Duration::from_secs(30);
        let now = Instant::now();
        assert!(limiter.once_per("k", period, now).is_ok());
        let left = limiter
            .once_per("k", period, now + Duration::from_secs(10))
            .unwrap_err();
        assert_eq!(left, Duration::from_secs(20));
        assert!(limiter.once_per("other", period, now).is_ok());
        assert!(
            limiter
                .once_per("k", period, now + Duration::from_secs(31))
                .is_ok()
        );
    }

    #[test]
    fn attempt_counts_before_the_result_is_known() {
        let limiter = RateLimiter::default();
        let keys = login_keys(IP, "a@b.test");
        let now = Instant::now();
        for _ in 0..5 {
            assert!(limiter.attempt(&keys, now).is_ok());
        }
        assert!(limiter.attempt(&keys, now).is_err());
        limiter.succeed(&keys);
        assert!(limiter.attempt(&keys, now).is_ok());
    }

    #[test]
    fn withdraw_takes_back_one_attempt_only() {
        let limiter = RateLimiter::default();
        let keys = vec!["ip:x".to_string()];
        let now = Instant::now();
        fail_n(&limiter, &keys, 3, now);
        assert!(limiter.attempt(&keys, now).is_ok());
        limiter.withdraw(&keys);
        // The three earlier failures still count: two more lock.
        fail_n(&limiter, &keys, 1, now);
        assert!(limiter.check(&keys, now).is_ok());
        fail_n(&limiter, &keys, 1, now);
        assert!(limiter.check(&keys, now).is_err());
    }

    #[test]
    fn withdraw_lifts_a_lock_the_attempt_itself_set() {
        let limiter = RateLimiter::default();
        let keys = vec!["ip:x".to_string()];
        let now = Instant::now();
        fail_n(&limiter, &keys, 4, now);
        assert!(limiter.attempt(&keys, now).is_ok());
        assert!(limiter.check(&keys, now).is_err());
        limiter.withdraw(&keys);
        assert!(limiter.check(&keys, now).is_ok());
    }
}
