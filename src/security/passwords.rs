//! Password policy and argon2id hashing.

use std::collections::HashSet;
use std::sync::LazyLock;

use std::sync::{Arc, Mutex, mpsc};

use anyhow::Context;
use argon2::password_hash::phc::{Output, ParamsString, Salt};
use argon2::{Algorithm, Argon2, Block, Params, PasswordHash, Version};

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
    hash_with(&mut Vec::new(), &crate::security::tokens::random_hex())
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

/// Most argon2 computations at once, and the number of threads that run
/// them. Each thread keeps one argon2 memory (~19 MiB with the default
/// parameters) for its whole life and reuses it, so a burst of sign-ins,
/// however long, takes at most this many of them. Allocating the memory per
/// call let glibc keep each freed block in a different arena: about 19 MiB
/// more per failed sign-in, up to ~160 MiB, which a 256 MiB container did
/// not survive.
const MAX_HASHING: usize = 2;

#[cfg(test)]
static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

static HASHING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_HASHING);

/// One argon2 computation, run on a hashing thread with that thread's
/// memory.
type Job = Box<dyn FnOnce(&mut Vec<Block>) + Send>;

/// The queue of the hashing threads, started on first use. The semaphore
/// lets at most [`MAX_HASHING`] jobs in, so the queue never holds more.
static WORKERS: LazyLock<Mutex<mpsc::Sender<Job>>> = LazyLock::new(|| {
    let (sender, receiver) = mpsc::channel::<Job>();
    let receiver = Arc::new(Mutex::new(receiver));
    for n in 0..MAX_HASHING {
        let receiver = Arc::clone(&receiver);
        std::thread::Builder::new()
            .name(format!("argon2-{n}"))
            .spawn(move || {
                let mut memory = Vec::new();
                loop {
                    // The lock is held only while waiting for the next job.
                    let job = match receiver.lock() {
                        Ok(queue) => queue.recv(),
                        Err(poisoned) => poisoned.into_inner().recv(),
                    };
                    let Ok(job) = job else { return };
                    job(&mut memory);
                }
            })
            .expect("starting a password hashing thread");
    }
    Mutex::new(sender)
});

/// Run one argon2 computation on a hashing thread, at most [`MAX_HASHING`]
/// at a time; other callers wait their turn without holding a thread.
async fn run_argon2<T: Send + 'static>(
    work: impl FnOnce(&mut Vec<Block>) -> T + Send + 'static,
) -> anyhow::Result<T> {
    let _permit = HASHING
        .acquire()
        .await
        .context("password hashing is shut down")?;
    let (reply, answer) = tokio::sync::oneshot::channel();
    let job: Job = Box::new(move |memory| {
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::SeqCst;
            let now = ACTIVE.fetch_add(1, SeqCst) + 1;
            PEAK.fetch_max(now, SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let out = work(memory);
        #[cfg(test)]
        ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        // The caller may have gone (request cancelled): nothing to do.
        let _ = reply.send(out);
    });
    WORKERS
        .lock()
        .map_err(|_| anyhow::anyhow!("password hashing is shut down"))?
        .send(job)
        .map_err(|_| anyhow::anyhow!("password hashing is shut down"))?;
    answer.await.context("password hashing task failed")
}

pub async fn hash(password: String) -> anyhow::Result<String> {
    run_argon2(move |memory| hash_with(memory, &password)).await?
}

/// Check a password against a stored hash. With no hash, a dummy hash is
/// verified anyway and the result is `false`.
pub async fn verify(password: String, hash: Option<String>) -> anyhow::Result<bool> {
    run_argon2(move |memory| {
        let (stored, real) = match &hash {
            Some(h) => (h.as_str(), true),
            None => (DUMMY_HASH.as_str(), false),
        };
        verify_with(memory, password.as_bytes(), stored) && real
    })
    .await
}

/// The first `params.block_count()` blocks of `memory`, grown if needed.
/// Argon2 overwrites every block on its first pass, so what a previous
/// computation left there does not matter.
fn blocks<'a>(memory: &'a mut Vec<Block>, params: &Params) -> &'a mut [Block] {
    let count = params.block_count();
    if memory.len() < count {
        memory.resize(count, Block::default());
    }
    &mut memory[..count]
}

/// Hash `password` with argon2id (crate defaults) and a random salt, into a
/// PHC string, using `memory`.
fn hash_with(memory: &mut Vec<Block>, password: &str) -> anyhow::Result<String> {
    let params = Params::default();
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone());
    let salt = Salt::generate();
    let mut out = [0u8; Params::DEFAULT_OUTPUT_LEN];
    argon2
        .hash_password_into_with_memory(
            password.as_bytes(),
            &salt,
            &mut out,
            blocks(memory, &params),
        )
        .map_err(|e| anyhow::anyhow!("argon2: {e}"))?;
    let hash = PasswordHash {
        algorithm: Algorithm::Argon2id.ident(),
        version: Some(Version::V0x13.into()),
        params: ParamsString::try_from(&params).map_err(|e| anyhow::anyhow!("argon2: {e}"))?,
        salt: Some(salt),
        hash: Some(Output::new(&out).map_err(|e| anyhow::anyhow!("argon2: {e}"))?),
    };
    Ok(hash.to_string())
}

/// Whether `password` matches the PHC string `stored`, using `memory`: the
/// algorithm, version and parameters come from `stored`, the output is
/// compared in constant time. A string that does not parse never matches.
fn verify_with(memory: &mut Vec<Block>, password: &[u8], stored: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(stored) else {
        return false;
    };
    let (Some(salt), Some(expected)) = (&parsed.salt, &parsed.hash) else {
        return false;
    };
    let Ok(algorithm) = Algorithm::try_from(parsed.algorithm.as_str()) else {
        return false;
    };
    let version = match parsed.version.map(Version::try_from).transpose() {
        Ok(version) => version.unwrap_or_default(),
        Err(_) => return false,
    };
    let Ok(params) = Params::try_from(&parsed) else {
        return false;
    };
    let mut buffer = [0u8; Output::MAX_LENGTH];
    let Some(out) = buffer.get_mut(..expected.len()) else {
        return false;
    };
    let argon2 = Argon2::new(algorithm, version, params.clone());
    if argon2
        .hash_password_into_with_memory(password, salt, &mut *out, blocks(memory, &params))
        .is_err()
    {
        return false;
    }
    // `Output`'s equality is constant time.
    Output::new(out).is_ok_and(|computed| &computed == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_made_by_the_crate_still_verify_and_ours_verify_there() {
        use argon2::{PasswordHasher, PasswordVerifier};
        let mut memory = Vec::new();
        // A hash stored before the hashing threads (crate API, own memory).
        let old = Argon2::default()
            .hash_password(b"correct horse battery staple")
            .unwrap()
            .to_string();
        assert!(verify_with(
            &mut memory,
            b"correct horse battery staple",
            &old
        ));
        assert!(!verify_with(
            &mut memory,
            b"wrong horse battery staple",
            &old
        ));
        // A hash made here reads back with the crate's own verifier.
        let ours = hash_with(&mut memory, "correct horse battery staple").unwrap();
        assert!(
            ours.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{ours}"
        );
        Argon2::default()
            .verify_password(b"correct horse battery staple", ours.as_str())
            .unwrap();
        assert!(
            Argon2::default()
                .verify_password(b"wrong horse battery staple", ours.as_str())
                .is_err()
        );
    }

    #[test]
    fn the_memory_is_reused_not_grown() {
        let mut memory = Vec::new();
        let stored = hash_with(&mut memory, "correct horse battery staple").unwrap();
        let size = memory.len();
        assert_eq!(size, Params::default().block_count());
        for _ in 0..3 {
            assert!(verify_with(
                &mut memory,
                b"correct horse battery staple",
                &stored
            ));
            assert!(!verify_with(&mut memory, b"guess guess guess", &stored));
        }
        assert_eq!(memory.len(), size);
        assert_eq!(memory.capacity(), size, "no reallocation");
    }

    #[test]
    fn broken_hashes_never_match() {
        let mut memory = Vec::new();
        for stored in [
            "",
            "not a hash",
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ",
            "$scrypt$ln=15,r=8,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNo",
            "$argon2id$v=99$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNoaGFzaGhhc2g",
        ] {
            assert!(
                !verify_with(&mut memory, b"anything at all", stored),
                "{stored}"
            );
        }
    }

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
