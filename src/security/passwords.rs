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
pub async fn hash(password: String) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || hash_blocking(&password))
        .await
        .context("password hashing task failed")?
}

/// Check a password against a stored hash. With no hash, a dummy hash is
/// verified anyway and the result is `false`.
pub async fn verify(password: String, hash: Option<String>) -> anyhow::Result<bool> {
    tokio::task::spawn_blocking(move || {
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
    .context("password verification task failed")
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
