//! Password policy and argon2id hashing.

use std::collections::HashSet;
use std::sync::LazyLock;

use anyhow::Context;
use argon2::{Argon2, PasswordHasher, PasswordVerifier};

/// Why a password is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordProblem {
    TooShort,
    TooLong,
    TooCommon,
}

const MIN_CHARS: usize = 12;
const MAX_BYTES: usize = 1024;

static COMMON: LazyLock<HashSet<String>> = LazyLock::new(|| {
    include_str!("common-passwords.txt")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_lowercase)
        .collect()
});

/// A hash of a random password, verified against when the account does not
/// exist so that the response time does not reveal it.
static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| {
    hash_blocking(&crate::security::tokens::random_hex())
        .expect("argon2 with default parameters cannot fail")
});

/// Check length (12 characters to 1024 bytes) and the common-password list.
pub fn check_policy(password: &str) -> Result<(), PasswordProblem> {
    if password.len() > MAX_BYTES {
        return Err(PasswordProblem::TooLong);
    }
    if password.chars().count() < MIN_CHARS {
        return Err(PasswordProblem::TooShort);
    }
    if COMMON.contains(&password.to_lowercase()) {
        return Err(PasswordProblem::TooCommon);
    }
    Ok(())
}

/// Hash a password with argon2id (crate defaults), off the async threads.
/// Build the dummy hash now, so the first sign-in with an unknown email
/// does not take longer than the others. Call once at start-up.
pub fn warm_up() {
    LazyLock::force(&DUMMY_HASH);
}

/// Most argon2 computations at once. Each uses ~19 MiB, so this bounds the
/// memory a burst of sign-in requests can take.
const MAX_HASHING: usize = 2;

#[cfg(test)]
static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

static HASHING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_HASHING);

/// Run one argon2 computation on the blocking pool, at most
/// [`MAX_HASHING`] at a time; other callers wait their turn.
async fn run_argon2<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> anyhow::Result<T> {
    let permit = HASHING
        .acquire()
        .await
        .context("password hashing is shut down")?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::SeqCst;
            let now = ACTIVE.fetch_add(1, SeqCst) + 1;
            PEAK.fetch_max(now, SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let out = work();
        #[cfg(test)]
        ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        out
    });
    task.await.context("password hashing task failed")
}

pub async fn hash(password: String) -> anyhow::Result<String> {
    run_argon2(move || hash_blocking(&password)).await?
}

/// Check a password against a stored hash. With no hash, a dummy hash is
/// verified anyway and the result is `false`.
pub async fn verify(password: String, hash: Option<String>) -> anyhow::Result<bool> {
    run_argon2(move || {
        let (stored, real) = match &hash {
            Some(h) => (h.as_str(), true),
            None => (DUMMY_HASH.as_str(), false),
        };
        let ok = Argon2::default()
            .verify_password(password.as_bytes(), stored)
            .is_ok();
        ok && real
    })
    .await
}

fn hash_blocking(password: &str) -> anyhow::Result<String> {
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!("argon2: {e}"))?;
    Ok(hash.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_up_builds_the_dummy_hash() {
        warm_up();
        assert!(std::sync::LazyLock::get(&DUMMY_HASH).is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn argon2_runs_at_most_two_at_a_time() {
        let tasks: Vec<_> = (0..8)
            .map(|_| tokio::spawn(verify("guess guess guess".into(), None)))
            .collect();
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        let peak = PEAK.load(std::sync::atomic::Ordering::SeqCst);
        assert!((1..=MAX_HASHING).contains(&peak), "peak {peak}");
    }

    #[test]
    fn policy() {
        assert_eq!(check_policy("short"), Err(PasswordProblem::TooShort));
        assert_eq!(
            check_policy(&"ả".repeat(11)),
            Err(PasswordProblem::TooShort)
        );
        assert_eq!(check_policy(&"ả".repeat(12)), Ok(()));
        assert_eq!(
            check_policy(&"x".repeat(1025)),
            Err(PasswordProblem::TooLong)
        );
        assert_eq!(
            check_policy("unbelievable"),
            Err(PasswordProblem::TooCommon)
        );
        assert_eq!(
            check_policy("UNBELIEVABLE"),
            Err(PasswordProblem::TooCommon)
        );
        assert_eq!(check_policy("correct horse battery staple"), Ok(()));
    }

    #[test]
    fn common_list_loaded() {
        assert!(COMMON.len() > 9_000);
        assert!(!COMMON.iter().any(|p| p.starts_with('#')));
    }

    #[tokio::test]
    async fn hash_then_verify() {
        let hash = hash("correct horse battery staple".into()).await.unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(
            verify("correct horse battery staple".into(), Some(hash.clone()))
                .await
                .unwrap()
        );
        assert!(
            !verify("wrong horse battery staple".into(), Some(hash))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn verify_without_hash_is_false() {
        assert!(!verify("anything at all".into(), None).await.unwrap());
    }
}
