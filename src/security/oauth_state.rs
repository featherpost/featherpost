//! Signed OAuth and Google flow state, kept in cookies between the start of
//! a flow and the provider's redirect back (docs/security.md §2). Every
//! value is signed under its own key derived from the preview key
//! ([`super::preview::derive_key`]), so none verifies as another kind of
//! token or as a preview link.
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
use hmac::Mac;

use super::preview::{canonical_i64, labelled_key, new_mac};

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

/// Key label for the Google notice cookie.
const GOOGLE_NOTICE_KEY_LABEL: &[u8] = b"featherpost google notice v1";

/// How long the Google notice cookie lives: the redirect that follows it.
pub const GOOGLE_NOTICE_TTL_SECS: i64 = 60;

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

/// What the Google callback leaves for the page it redirects to, so that
/// the callback's `code` and `state` leave the address bar: a refusal
/// `code` from the services (`google_unlinked`, `disabled`,
/// `google_wrong_account`, ...) with the Google address it is about, and
/// for an invite its row ID (the invite page is shown again). Kept in a
/// signed cookie for [`GOOGLE_NOTICE_TTL_SECS`]. `Debug` hides the
/// address.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GoogleNotice {
    pub code: Option<String>,
    pub email: Option<String>,
    pub link_id: Option<i64>,
    /// Unix seconds.
    pub expires_at: i64,
}

impl std::fmt::Debug for GoogleNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleNotice")
            .field("code", &self.code)
            .field("email", &self.email.as_ref().map(|_| "…"))
            .field("link_id", &self.link_id)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// The signed Google notice cookie value for `notice`, valid until its
/// `expires_at`.
pub fn sign_google_notice(key: &[u8; 32], notice: &GoogleNotice) -> String {
    // Strings and numbers only: serializing cannot fail.
    let json = serde_json::to_vec(notice).expect("a Google notice serializes to JSON");
    let payload = URL_SAFE_NO_PAD.encode(json);
    let mut mac = new_mac(&labelled_key(key, GOOGLE_NOTICE_KEY_LABEL));
    mac.update(payload.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload}.{tag}")
}

/// The [`GoogleNotice`] of a valid notice cookie: signed with the notice
/// key derived from `key`, not expired at `now`, and not expiring more
/// than [`GOOGLE_NOTICE_TTL_SECS`] ahead.
pub fn verify_google_notice(key: &[u8; 32], value: &str, now: i64) -> Option<GoogleNotice> {
    let (payload, tag) = value.split_once('.')?;
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = new_mac(&labelled_key(key, GOOGLE_NOTICE_KEY_LABEL));
    mac.update(payload.as_bytes());
    // Constant-time comparison.
    mac.verify_slice(&tag).ok()?;
    let json = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let notice: GoogleNotice = serde_json::from_slice(&json).ok()?;
    if now > notice.expires_at || notice.expires_at > now.saturating_add(GOOGLE_NOTICE_TTL_SECS) {
        return None;
    }
    Some(notice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::preview::{sign, sign_page, verify_page};

    const KEY: [u8; 32] = [7; 32];
    const NOW: i64 = 1_800_000_000;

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
    fn google_notice_round_trips_and_refuses_tampering_and_age() {
        let key = [7_u8; 32];
        let notice = GoogleNotice {
            code: Some("google_unlinked".into()),
            email: Some("lan@gmail.com".into()),
            link_id: None,
            expires_at: 1_000 + GOOGLE_NOTICE_TTL_SECS,
        };
        let value = sign_google_notice(&key, &notice);
        assert_eq!(
            verify_google_notice(&key, &value, 1_000),
            Some(notice.clone())
        );
        assert!(!format!("{notice:?}").contains("lan@"));
        // Expired, too far ahead, another key, a changed payload.
        assert_eq!(verify_google_notice(&key, &value, 1_061), None);
        assert_eq!(verify_google_notice(&key, &value, 900), None);
        assert_eq!(verify_google_notice(&[8_u8; 32], &value, 1_000), None);
        let (payload, tag) = value.split_once('.').unwrap();
        let forged = format!("{}A.{tag}", payload);
        assert_eq!(verify_google_notice(&key, &forged, 1_000), None);
        // Another cookie's signature does not pass as a notice.
        let setup = InviteSetup {
            link_id: 1,
            subject: "s".into(),
            email: "lan@gmail.com".into(),
            name: None,
            expires_at: 1_060,
        };
        assert_eq!(
            verify_google_notice(&key, &sign_invite_setup(&key, &setup), 1_000),
            None
        );
    }
}
