//! Signed, short-lived preview links (docs/security.md §2).
//!
//! A token is `{post_id}.{expires_at}.{mac}`: `expires_at` in unix seconds,
//! `mac` the HMAC-SHA256 of `{post_id}.{expires_at}` under the preview key,
//! in base64url without padding.
//!
//! A theme preview token is `t.{key}.{expires_at}.{mac}`: `key` is
//! `default` or `name@version`, and `mac` the HMAC-SHA256 of
//! `t.{key}.{expires_at}` under a key derived from the preview key with its
//! own label, so a post token never verifies as a theme token or the reverse.
//!
//! A page preview token (the files of an HTML post, any status and version)
//! is `{post_id}.{version}.{expires_at}.{mac}`: `mac` the HMAC-SHA256 of
//! `{post_id}.{version}.{expires_at}` under a key derived with a third
//! label, so it is neither a post nor a theme token.
//!
//! The Google Drive connect cookie is `{state}.{verifier}.{expires_at}.{mac}`
//! under a fourth derived key: the OAuth state and PKCE verifier the
//! callback needs, for [`OAUTH_TTL_SECS`].
//!
//! The invite setup cookie is `{payload}.{mac}`: `payload` the base64url
//! JSON of an [`InviteSetup`] (invite row ID, Google `sub`, address, name,
//! expiry) and `mac` under a fifth derived key, for
//! [`INVITE_SETUP_TTL_SECS`].
//!
//! The Google sign-in flow cookie is `{payload}.{mac}`: `payload` the
//! base64url JSON of a [`GoogleFlow`] (purpose, state, nonce, PKCE
//! verifier) with its expiry, and `mac` under a sixth derived key, for
//! [`OAUTH_TTL_SECS`]. The "choose another Google account" button of an
//! invite carries `{link_id}.{expires_at}.{mac}` under a seventh, for as
//! long.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// How long a preview link stays valid, in seconds (30 minutes).
pub const PREVIEW_TTL_SECS: i64 = 1800;

/// Domain separation: the preview key is not the session secret itself.
const KEY_LABEL: &[u8] = b"featherpost preview v1";

/// Domain separation between post and theme preview tokens.
const THEME_KEY_LABEL: &[u8] = b"featherpost theme preview v1";

/// Domain separation of page preview tokens from post and theme tokens.
const PAGE_KEY_LABEL: &[u8] = b"featherpost page preview v1";

/// Domain separation of the Drive connect cookie from preview tokens.
const OAUTH_KEY_LABEL: &[u8] = b"featherpost drive oauth v1";

/// How long a Drive connect may take, in seconds (10 minutes).
pub const OAUTH_TTL_SECS: i64 = 600;

/// Domain separation of the invite setup cookie from every other token.
const INVITE_SETUP_KEY_LABEL: &[u8] = b"featherpost invite setup v1";

/// How long the first-time setup after Google stays open, in seconds
/// (10 minutes).
pub const INVITE_SETUP_TTL_SECS: i64 = 600;

/// Domain separation of the Google sign-in flow cookie.
const GOOGLE_FLOW_KEY_LABEL: &[u8] = b"featherpost google flow v1";

/// Domain separation of the invite retry value.
const INVITE_RETRY_KEY_LABEL: &[u8] = b"featherpost invite retry v1";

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

/// A verified theme preview token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeToken {
    /// `default` or `name@version`, as signed. Only its characters are
    /// checked here: the theme services parse it.
    pub key: String,
    /// Unix seconds.
    pub expires_at: i64,
}

/// A theme preview token for theme `key`, valid until `expires_at`.
pub fn sign_theme(key: &[u8; 32], theme_key: &str, expires_at: i64) -> String {
    let payload = format!("t.{theme_key}.{expires_at}");
    let mut mac = new_mac(&theme_mac_key(key));
    mac.update(payload.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload}.{tag}")
}

/// The theme key and expiry of a valid theme token: signed with the theme
/// key derived from `key`, not expired at `now`, not expiring more than
/// [`PREVIEW_TTL_SECS`] ahead, and naming a key of lowercase letters,
/// digits, `-`, `.` and `@` only (so the token is a plain cookie value).
pub fn verify_theme(key: &[u8; 32], token: &str, now: i64) -> Option<ThemeToken> {
    let (payload, tag) = token.rsplit_once('.')?;
    let (head, expires_text) = payload.rsplit_once('.')?;
    let theme_key = head.strip_prefix("t.")?;
    let key_chars_ok = !theme_key.is_empty()
        && theme_key.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'@')
        });
    if !key_chars_ok {
        return None;
    }
    let expires_at = canonical_i64(expires_text)?;
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = new_mac(&theme_mac_key(key));
    mac.update(payload.as_bytes());
    // Constant-time comparison.
    mac.verify_slice(&tag).ok()?;
    if now > expires_at || expires_at > now.saturating_add(PREVIEW_TTL_SECS) {
        return None;
    }
    Some(ThemeToken {
        key: theme_key.to_string(),
        expires_at,
    })
}

/// The key theme tokens are signed with: HMAC-SHA256(preview key, label).
fn theme_mac_key(key: &[u8; 32]) -> [u8; 32] {
    labelled_key(key, THEME_KEY_LABEL)
}

/// A verified page preview token: version `version` of HTML post `post_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageToken {
    pub post_id: i64,
    pub version: i64,
}

/// A page preview token for version `version` of post `post_id`, valid
/// until `expires_at` (unix seconds).
pub fn sign_page(key: &[u8; 32], post_id: i64, version: i64, expires_at: i64) -> String {
    let payload = format!("{post_id}.{version}.{expires_at}");
    let mut mac = new_mac(&labelled_key(key, PAGE_KEY_LABEL));
    mac.update(payload.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload}.{tag}")
}

/// The post and version of a valid page token: signed with the page key
/// derived from `key`, not expired at `now`, and not expiring more than
/// [`PREVIEW_TTL_SECS`] ahead.
pub fn verify_page(key: &[u8; 32], token: &str, now: i64) -> Option<PageToken> {
    let (payload, tag) = token.rsplit_once('.')?;
    let mut fields = payload.split('.');
    let post_id = canonical_i64(fields.next()?)?;
    let version = canonical_i64(fields.next()?)?;
    let expires_at = canonical_i64(fields.next()?)?;
    if fields.next().is_some() {
        return None;
    }
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = new_mac(&labelled_key(key, PAGE_KEY_LABEL));
    mac.update(payload.as_bytes());
    // Constant-time comparison.
    mac.verify_slice(&tag).ok()?;
    if now > expires_at || expires_at > now.saturating_add(PREVIEW_TTL_SECS) {
        return None;
    }
    Some(PageToken { post_id, version })
}

/// The signed Drive connect cookie value for `state` and `verifier`
/// (base64url or hex: no `.`), valid until `expires_at`.
pub fn sign_oauth(key: &[u8; 32], state: &str, verifier: &str, expires_at: i64) -> String {
    let payload = format!("{state}.{verifier}.{expires_at}");
    let mut mac = new_mac(&labelled_key(key, OAUTH_KEY_LABEL));
    mac.update(payload.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload}.{tag}")
}

/// The `(state, verifier)` of a valid Drive connect cookie: signed with the
/// OAuth key derived from `key`, not expired at `now`, and not expiring
/// more than [`OAUTH_TTL_SECS`] ahead.
pub fn verify_oauth(key: &[u8; 32], value: &str, now: i64) -> Option<(String, String)> {
    let (payload, tag) = value.rsplit_once('.')?;
    let mut fields = payload.split('.');
    let state = fields.next().filter(|s| !s.is_empty())?;
    let verifier = fields.next().filter(|s| !s.is_empty())?;
    let expires_at = canonical_i64(fields.next()?)?;
    if fields.next().is_some() {
        return None;
    }
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = new_mac(&labelled_key(key, OAUTH_KEY_LABEL));
    mac.update(payload.as_bytes());
    // Constant-time comparison.
    mac.verify_slice(&tag).ok()?;
    if now > expires_at || expires_at > now.saturating_add(OAUTH_TTL_SECS) {
        return None;
    }
    Some((state.to_string(), verifier.to_string()))
}

/// An invite after Google confirmed the invited address: what the
/// first-time setup page needs, kept in a signed cookie for
/// [`INVITE_SETUP_TTL_SECS`] ([`sign_invite_setup`]). It
/// names the invite by its row ID, never by its token. `Debug` hides the
/// address and the name.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InviteSetup {
    pub link_id: i64,
    /// The Google `sub` that will be linked to the new account.
    pub subject: String,
    /// The invite's address, lower-cased.
    pub email: String,
    /// The `name` claim, to prefill the display name.
    pub name: Option<String>,
    /// Unix seconds.
    pub expires_at: i64,
}

impl std::fmt::Debug for InviteSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InviteSetup")
            .field("link_id", &self.link_id)
            .field("subject", &self.subject)
            .field("email", &"…")
            .field("name", &self.name.as_ref().map(|_| "…"))
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// The signed invite setup cookie value for `setup`, valid until its
/// `expires_at`.
pub fn sign_invite_setup(key: &[u8; 32], setup: &InviteSetup) -> String {
    // Strings and numbers only: serializing cannot fail.
    let json = serde_json::to_vec(setup).expect("an invite setup serializes to JSON");
    let payload = URL_SAFE_NO_PAD.encode(json);
    let mut mac = new_mac(&labelled_key(key, INVITE_SETUP_KEY_LABEL));
    mac.update(payload.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload}.{tag}")
}

/// The [`InviteSetup`] of a valid setup cookie: signed with the setup key
/// derived from `key`, not expired at `now`, and not expiring more than
/// [`INVITE_SETUP_TTL_SECS`] ahead.
pub fn verify_invite_setup(key: &[u8; 32], value: &str, now: i64) -> Option<InviteSetup> {
    let (payload, tag) = value.split_once('.')?;
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = new_mac(&labelled_key(key, INVITE_SETUP_KEY_LABEL));
    mac.update(payload.as_bytes());
    // Constant-time comparison.
    mac.verify_slice(&tag).ok()?;
    let json = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let setup: InviteSetup = serde_json::from_slice(&json).ok()?;
    if now > setup.expires_at || setup.expires_at > now.saturating_add(INVITE_SETUP_TTL_SECS) {
        return None;
    }
    Some(setup)
}

/// What a Google sign-in was started for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FlowPurpose {
    /// The sign-in page, back to `next` (already checked) afterwards.
    SignIn { next: String },
    /// An invite, by its row ID (never its token).
    Invite { link_id: i64 },
    /// Linking Google to the signed-in account `user_id`.
    Link { user_id: i64 },
}

/// One Google sign-in between its start and Google's redirect back.
/// `Debug` hides the state, nonce and verifier.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GoogleFlow {
    pub purpose: FlowPurpose,
    pub state: String,
    pub nonce: String,
    pub verifier: String,
    /// Google was asked to show its account chooser.
    pub select_account: bool,
}

impl std::fmt::Debug for GoogleFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleFlow")
            .field("purpose", &self.purpose)
            .field("state", &"…")
            .field("nonce", &"…")
            .field("verifier", &"…")
            .field("select_account", &self.select_account)
            .finish()
    }
}

/// A flow and its expiry, as signed.
#[derive(serde::Serialize, serde::Deserialize)]
struct SignedFlow {
    flow: GoogleFlow,
    expires_at: i64,
}

/// The signed Google flow cookie value for `flow`, valid until `expires_at`.
pub fn sign_google_flow(key: &[u8; 32], flow: &GoogleFlow, expires_at: i64) -> String {
    let signed = SignedFlow {
        flow: flow.clone(),
        expires_at,
    };
    // Strings, numbers and booleans only: serializing cannot fail.
    let json = serde_json::to_vec(&signed).expect("a Google flow serializes to JSON");
    let payload = URL_SAFE_NO_PAD.encode(json);
    let mut mac = new_mac(&labelled_key(key, GOOGLE_FLOW_KEY_LABEL));
    mac.update(payload.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload}.{tag}")
}

/// The [`GoogleFlow`] of a valid flow cookie: signed with the flow key
/// derived from `key`, not expired at `now`, and not expiring more than
/// [`OAUTH_TTL_SECS`] ahead.
pub fn verify_google_flow(key: &[u8; 32], value: &str, now: i64) -> Option<GoogleFlow> {
    let (payload, tag) = value.split_once('.')?;
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = new_mac(&labelled_key(key, GOOGLE_FLOW_KEY_LABEL));
    mac.update(payload.as_bytes());
    // Constant-time comparison.
    mac.verify_slice(&tag).ok()?;
    let json = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let signed: SignedFlow = serde_json::from_slice(&json).ok()?;
    if now > signed.expires_at || signed.expires_at > now.saturating_add(OAUTH_TTL_SECS) {
        return None;
    }
    Some(signed.flow)
}

/// The value that lets "choose another Google account" start a new flow
/// for the invite `link_id`, valid until `expires_at`.
pub fn sign_invite_retry(key: &[u8; 32], link_id: i64, expires_at: i64) -> String {
    let payload = format!("{link_id}.{expires_at}");
    let mut mac = new_mac(&labelled_key(key, INVITE_RETRY_KEY_LABEL));
    mac.update(payload.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload}.{tag}")
}

/// The invite row ID of a valid retry value: signed with the retry key
/// derived from `key`, not expired at `now`, and not expiring more than
/// [`OAUTH_TTL_SECS`] ahead.
pub fn verify_invite_retry(key: &[u8; 32], value: &str, now: i64) -> Option<i64> {
    let (payload, tag) = value.rsplit_once('.')?;
    let (id_text, expires_text) = payload.split_once('.')?;
    let link_id = canonical_i64(id_text)?;
    let expires_at = canonical_i64(expires_text)?;
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = new_mac(&labelled_key(key, INVITE_RETRY_KEY_LABEL));
    mac.update(payload.as_bytes());
    // Constant-time comparison.
    mac.verify_slice(&tag).ok()?;
    if now > expires_at || expires_at > now.saturating_add(OAUTH_TTL_SECS) {
        return None;
    }
    Some(link_id)
}

/// HMAC-SHA256(preview key, label): the key of one kind of token.
fn labelled_key(key: &[u8; 32], label: &[u8]) -> [u8; 32] {
    let mut mac = new_mac(key);
    mac.update(label);
    mac.finalize().into_bytes().into()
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
    fn theme_sign_then_verify() {
        let expires = NOW + PREVIEW_TTL_SECS;
        let token = sign_theme(&KEY, "paper@1.2.3", expires);
        assert!(
            token.starts_with(&format!("t.paper@1.2.3.{expires}.")),
            "{token}"
        );
        assert_eq!(
            verify_theme(&KEY, &token, NOW),
            Some(ThemeToken {
                key: "paper@1.2.3".into(),
                expires_at: expires
            })
        );
        let builtin = sign_theme(&KEY, "default", expires);
        assert_eq!(verify_theme(&KEY, &builtin, NOW).unwrap().key, "default");
    }

    #[test]
    fn theme_token_rejects_tampering_and_expiry() {
        let expires = NOW + 600;
        let token = sign_theme(&KEY, "paper@1.0.0", expires);
        let mac = token.rsplit('.').next().unwrap().to_string();
        // Another theme, another expiry, the same MAC.
        assert_eq!(
            verify_theme(&KEY, &format!("t.paper@1.0.1.{expires}.{mac}"), NOW),
            None
        );
        assert_eq!(
            verify_theme(&KEY, &format!("t.paper@1.0.0.{}.{mac}", expires + 1), NOW),
            None
        );
        // Another key, expired, too far ahead.
        assert_eq!(verify_theme(&[8; 32], &token, NOW), None);
        assert_eq!(verify_theme(&KEY, &token, expires + 1), None);
        let far = sign_theme(&KEY, "paper@1.0.0", NOW + PREVIEW_TTL_SECS + 1);
        assert_eq!(verify_theme(&KEY, &far, NOW), None);
        // Keys with characters a theme key never has.
        for key in ["", "a;b", "a b", "../x@1.0.0", "Paper@1.0.0", "a=b"] {
            let token = sign_theme(&KEY, key, expires);
            assert_eq!(verify_theme(&KEY, &token, NOW), None, "{key}");
        }
        for bad in [
            "",
            "t.",
            "t..1.x",
            "paper@1.0.0.1800000600.abc",
            &format!("{token}="),
        ] {
            assert_eq!(verify_theme(&KEY, bad, NOW), None, "{bad}");
        }
    }

    #[test]
    fn post_and_theme_tokens_are_not_interchangeable() {
        let expires = NOW + 600;
        // A post token is never a theme token, nor the reverse.
        let post = sign(&KEY, 42, expires);
        assert_eq!(verify_theme(&KEY, &post, NOW), None);
        assert_eq!(verify_theme(&KEY, &format!("t.{post}"), NOW), None);
        let theme = sign_theme(&KEY, "default", expires);
        assert_eq!(verify(&KEY, &theme, NOW), None);
        // Same payload shape under the post label: the MACs differ.
        let theme_mac = theme.rsplit('.').next().unwrap();
        let post_mac = sign(&KEY, 42, expires);
        assert_ne!(theme_mac, post_mac.rsplit('.').next().unwrap());
        let forged = format!("t.default.{expires}.{}", {
            let mut mac = new_mac(&KEY);
            mac.update(format!("t.default.{expires}").as_bytes());
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        });
        assert_eq!(
            verify_theme(&KEY, &forged, NOW),
            None,
            "signed with the post key, not the theme key"
        );
    }

    #[test]
    fn page_sign_then_verify() {
        let expires = NOW + PREVIEW_TTL_SECS;
        let token = sign_page(&KEY, 42, 3, expires);
        assert!(token.starts_with(&format!("42.3.{expires}.")), "{token}");
        assert_eq!(
            verify_page(&KEY, &token, NOW),
            Some(PageToken {
                post_id: 42,
                version: 3
            })
        );
        assert_eq!(verify_page(&KEY, &token, expires).unwrap().version, 3);
    }

    #[test]
    fn page_token_rejects_tampering_and_expiry() {
        let expires = NOW + 600;
        let token = sign_page(&KEY, 42, 3, expires);
        let mac = token.rsplit('.').next().unwrap().to_string();
        // Another post, version or expiry with the same MAC.
        for forged in [
            format!("43.3.{expires}.{mac}"),
            format!("42.4.{expires}.{mac}"),
            format!("42.3.{}.{mac}", expires + 1),
        ] {
            assert_eq!(verify_page(&KEY, &forged, NOW), None, "{forged}");
        }
        assert_eq!(verify_page(&[8; 32], &token, NOW), None);
        assert_eq!(verify_page(&KEY, &token, expires + 1), None);
        let far = sign_page(&KEY, 42, 3, NOW + PREVIEW_TTL_SECS + 1);
        assert_eq!(verify_page(&KEY, &far, NOW), None);
        for bad in [
            "",
            "...",
            "42.3.1800000600",
            "42.v3.1800000600.abc",
            "42.03.1800000600.abc",
            &format!("{token}="),
            &format!("{token}.x"),
            &format!("042.3.{expires}.{mac}"),
        ] {
            assert_eq!(verify_page(&KEY, bad, NOW), None, "{bad}");
        }
    }

    #[test]
    fn page_tokens_are_not_post_or_theme_tokens() {
        let expires = NOW + 600;
        let page = sign_page(&KEY, 42, 3, expires);
        assert_eq!(verify(&KEY, &page, NOW), None);
        assert_eq!(verify_theme(&KEY, &page, NOW), None);
        let post = sign(&KEY, 42, expires);
        assert_eq!(verify_page(&KEY, &post, NOW), None);
        let theme = sign_theme(&KEY, "default", expires);
        assert_eq!(verify_page(&KEY, &theme, NOW), None);
        // The page payload signed with the post or theme key does not verify.
        let payload = format!("42.3.{expires}");
        for key in [KEY, theme_mac_key(&KEY)] {
            let mut mac = new_mac(&key);
            mac.update(payload.as_bytes());
            let forged = format!(
                "{payload}.{}",
                URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
            );
            assert_eq!(verify_page(&KEY, &forged, NOW), None);
        }
    }

    #[test]
    fn oauth_cookie_round_trips_and_expires() {
        let value = sign_oauth(&KEY, "abc123", "ver-ifier_x", NOW + OAUTH_TTL_SECS);
        assert_eq!(
            verify_oauth(&KEY, &value, NOW),
            Some(("abc123".to_string(), "ver-ifier_x".to_string()))
        );
        assert_eq!(verify_oauth(&KEY, &value, NOW + OAUTH_TTL_SECS + 1), None);
        assert_eq!(verify_oauth(&[8; 32], &value, NOW), None);
        // Too far ahead, tampered, or another kind of token.
        let far = sign_oauth(&KEY, "abc123", "v", NOW + OAUTH_TTL_SECS + 60);
        assert_eq!(verify_oauth(&KEY, &far, NOW), None);
        let tampered = value.replacen("abc123", "abc124", 1);
        assert_eq!(verify_oauth(&KEY, &tampered, NOW), None);
        let page = sign_page(&KEY, 1, 2, NOW + 60);
        assert_eq!(verify_oauth(&KEY, &page, NOW), None);
        assert_eq!(verify_page(&KEY, &value, NOW), None);
    }

    fn flow(purpose: FlowPurpose) -> GoogleFlow {
        GoogleFlow {
            purpose,
            state: "st".into(),
            nonce: "no".into(),
            verifier: "ve".into(),
            select_account: false,
        }
    }

    #[test]
    fn google_flow_round_trips_every_purpose() {
        for purpose in [
            FlowPurpose::SignIn {
                next: "/admin/posts?x=1.2".into(),
            },
            FlowPurpose::Invite { link_id: 7 },
            FlowPurpose::Link { user_id: 3 },
        ] {
            let f = flow(purpose);
            let value = sign_google_flow(&KEY, &f, NOW + OAUTH_TTL_SECS);
            assert_eq!(verify_google_flow(&KEY, &value, NOW), Some(f));
        }
    }

    #[test]
    fn google_flow_rejects_tampering_expiry_and_other_tokens() {
        let f = flow(FlowPurpose::Link { user_id: 3 });
        let value = sign_google_flow(&KEY, &f, NOW + 60);
        assert_eq!(verify_google_flow(&KEY, &value, NOW + 61), None);
        assert_eq!(verify_google_flow(&[8; 32], &value, NOW), None);
        let far = sign_google_flow(&KEY, &f, NOW + OAUTH_TTL_SECS + 1);
        assert_eq!(verify_google_flow(&KEY, &far, NOW), None);
        // Another payload under the same tag.
        let other = sign_google_flow(&KEY, &flow(FlowPurpose::Link { user_id: 4 }), NOW + 60);
        let forged = format!(
            "{}.{}",
            other.split_once('.').unwrap().0,
            value.split_once('.').unwrap().1
        );
        assert_eq!(verify_google_flow(&KEY, &forged, NOW), None);
        // An invite setup value is not a flow, nor the reverse.
        let setup = InviteSetup {
            link_id: 1,
            subject: "s".into(),
            email: "a@b.c".into(),
            name: None,
            expires_at: NOW + 60,
        };
        let setup_value = sign_invite_setup(&KEY, &setup);
        assert_eq!(verify_google_flow(&KEY, &setup_value, NOW), None);
        assert_eq!(verify_invite_setup(&KEY, &value, NOW), None);
        let shown = format!("{f:?}");
        assert!(
            !shown.contains("\"st\"") && !shown.contains("\"ve\""),
            "{shown}"
        );
    }

    #[test]
    fn invite_retry_round_trips_and_expires() {
        let value = sign_invite_retry(&KEY, 9, NOW + 60);
        assert_eq!(verify_invite_retry(&KEY, &value, NOW), Some(9));
        assert_eq!(verify_invite_retry(&KEY, &value, NOW + 61), None);
        assert_eq!(verify_invite_retry(&[8; 32], &value, NOW), None);
        let tampered = value.replacen("9.", "8.", 1);
        assert_eq!(verify_invite_retry(&KEY, &tampered, NOW), None);
        let far = sign_invite_retry(&KEY, 9, NOW + OAUTH_TTL_SECS + 1);
        assert_eq!(verify_invite_retry(&KEY, &far, NOW), None);
        // A post preview token of the same shape is not a retry value.
        assert_eq!(
            verify_invite_retry(&KEY, &sign(&KEY, 9, NOW + 60), NOW),
            None
        );
    }

    #[test]
    fn keys_are_derived_and_random() {
        assert_eq!(derive_key(b"secret"), derive_key(b"secret"));
        assert_ne!(derive_key(b"secret"), derive_key(b"other"));
        assert_ne!(derive_key(b"secret"), [0; 32]);
        assert_ne!(random_key(), random_key());
    }
}
