//! Self-contained rendering building blocks.

pub mod admin;
pub mod doc;
pub mod fonts;
pub mod front_matter;
pub mod i18n;
pub mod markdown;
pub mod media_url;
pub mod sanitize;
pub mod slug;
pub mod xml;

/// FNV-1a 64 hash of `bytes`, used to bust caches.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_extend(0xcbf2_9ce4_8422_2325, bytes)
}

/// Continues an FNV-1a 64 hash with more bytes.
pub fn fnv1a64_extend(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}
