//! Signed, short-lived preview links (docs/security.md §2).
//!
//! A token is `{post_id}.{expires_at}.{mac}`: `expires_at` in unix seconds,
//! `mac` the HMAC-SHA256 of `{post_id}.{expires_at}` under the preview key,
//! in base64url without padding.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// How long a preview link stays valid, in seconds (30 minutes).
pub const PREVIEW_TTL_SECS: i64 = 1800;

/// Domain separation: the preview key is not the session secret itself.
const KEY_LABEL: &[u8] = b"featherpost preview v1";

/// The preview key for a `SESSION_SECRET`: HMAC-SHA256(secret, label).
pub fn derive_key(secret: &[u8]) -> [u8; 32] {
    let mut mac = new_mac(secret);
    mac.update(KEY_LABEL);
    mac.finalize().into_bytes().into()
}

/// 32 random bytes: the preview key when there is no secret (local mode).
pub fn random_key() -> [u8; 32] {
    let mut key = [0_u8; 32];
    // The OS random source failing means the system cannot provide secrets at all.
    getrandom::fill(&mut key).expect("OS random number generator unavailable");
    key
}

/// A token for `post_id`, valid until `expires_at` (unix seconds).
pub fn sign(key: &[u8; 32], post_id: i64, expires_at: i64) -> String {
    let payload = format!("{post_id}.{expires_at}");
    let mut mac = new_mac(key);
    mac.update(payload.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload}.{tag}")
}

/// The post ID of a valid token: signed with `key`, not expired at `now`,
/// and not expiring more than [`PREVIEW_TTL_SECS`] ahead.
pub fn verify(key: &[u8; 32], token: &str, now: i64) -> Option<i64> {
    let (payload, tag) = token.rsplit_once('.')?;
    let (id_text, expires_text) = payload.split_once('.')?;
    let post_id = canonical_i64(id_text)?;
    let expires_at = canonical_i64(expires_text)?;
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = new_mac(key);
    mac.update(payload.as_bytes());
    // Constant-time comparison.
    mac.verify_slice(&tag).ok()?;
    if now > expires_at || expires_at > now.saturating_add(PREVIEW_TTL_SECS) {
        return None;
    }
    Some(post_id)
}

/// A number written exactly as `sign` writes it: no sign, no leading zero.
fn canonical_i64(text: &str) -> Option<i64> {
    let value: i64 = text.parse().ok()?;
    (value.to_string() == text).then_some(value)
}

fn new_mac(key: &[u8]) -> HmacSha256 {
    // HMAC accepts keys of any length.
    HmacSha256::new_from_slice(key).expect("HMAC takes keys of any length")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];
    const NOW: i64 = 1_800_000_000;

    #[test]
    fn sign_then_verify() {
        let token = sign(&KEY, 42, NOW + PREVIEW_TTL_SECS);
        assert!(token.starts_with(&format!("42.{}.", NOW + PREVIEW_TTL_SECS)));
        let mac = token.rsplit('.').next().unwrap();
        // 32 bytes in base64url without padding.
        assert_eq!(mac.len(), 43);
        assert!(
            mac.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        assert_eq!(verify(&KEY, &token, NOW), Some(42));
        assert_eq!(verify(&KEY, &token, NOW + PREVIEW_TTL_SECS), Some(42));
    }

    #[test]
    fn preview_token_rejects_tampering_and_expiry() {
        let expires = NOW + 600;
        let token = sign(&KEY, 42, expires);
        let mac = token.rsplit('.').next().unwrap().to_string();

        // Another post, another expiry, the same MAC.
        assert_eq!(verify(&KEY, &format!("43.{expires}.{mac}"), NOW), None);
        assert_eq!(
            verify(&KEY, &format!("42.{}.{mac}", expires + 1), NOW),
            None
        );
        // One byte of the MAC changed.
        let mut bytes = mac.clone().into_bytes();
        bytes[0] = if bytes[0] == b'A' { b'B' } else { b'A' };
        let flipped = String::from_utf8(bytes).unwrap();
        assert_eq!(verify(&KEY, &format!("42.{expires}.{flipped}"), NOW), None);
        // Another key.
        assert_eq!(verify(&[8; 32], &token, NOW), None);

        // Expired.
        assert_eq!(verify(&KEY, &token, expires + 1), None);
        // Expiring too far ahead, even when correctly signed.
        let far = sign(&KEY, 42, NOW + PREVIEW_TTL_SECS + 1);
        assert_eq!(verify(&KEY, &far, NOW), None);

        // Garbage.
        for bad in [
            "",
            ".",
            "..",
            "42",
            "42.1",
            "a.b.c",
            "42.x.abc",
            "x.1800000600.abc",
            "42.1800000600.",
            "42.1800000600.!!!",
            &format!("{token}.extra"),
            &format!("42.{expires}.{mac}="),
            &format!("+42.{expires}.{mac}"),
            &format!("042.{expires}.{mac}"),
        ] {
            assert_eq!(verify(&KEY, bad, NOW), None, "{bad}");
        }
    }

    #[test]
    fn keys_are_derived_and_random() {
        assert_eq!(derive_key(b"secret"), derive_key(b"secret"));
        assert_ne!(derive_key(b"secret"), derive_key(b"other"));
        assert_ne!(derive_key(b"secret"), [0; 32]);
        assert_ne!(random_key(), random_key());
    }
}
