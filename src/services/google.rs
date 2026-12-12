//! What Google sign-in and the Drive connection share: the endpoints, PKCE,
//! the callback address and the ID token (the claims of the one that came
//! straight from Google's token endpoint over TLS).
//!
//! Nothing here logs or puts into an error text the client secret, the
//! code, the PKCE verifier or an ID token.

use std::io::Read as _;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::config::{Config, DeployMode, GoogleClient};
use crate::services::backup::is_loopback_host;

/// An ID token whose `exp` passed less than this many seconds ago is accepted.
const EXP_SKEW_SECS: i64 = 60;
/// Longest token answer read into memory.
const TOKEN_BODY_MAX: u64 = 1024 * 1024;

/// The Google endpoints (injectable for tests).
#[derive(Debug, Clone)]
pub struct GoogleEndpoints {
    pub auth: String,
    pub token: String,
}

impl GoogleEndpoints {
    pub fn google() -> Self {
        Self {
            auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
        }
    }
}

/// The verified claims of an ID token. `Debug` hides the email and name.
#[derive(Clone, PartialEq, Eq)]
pub struct IdClaims {
    pub sub: String,
    /// Trimmed and lower-cased.
    pub email: String,
    pub name: Option<String>,
}

impl std::fmt::Debug for IdClaims {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdClaims")
            .field("sub", &self.sub)
            .field("email", &"…")
            .field("name", &self.name.as_ref().map(|_| "…"))
            .finish()
    }
}

/// Why Google sign-in failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoogleError {
    /// The person said no on Google's page.
    Denied,
    /// Google could not be reached (or its answer could not be read).
    Transport(String),
    /// Google answered, but not with a usable, matching ID token; the text
    /// names the check that failed.
    Rejected(&'static str),
}

impl GoogleError {
    /// A stable code for the audit log and the sign-in page.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Denied => "google_denied",
            Self::Transport(_) => "google_transport",
            Self::Rejected(_) => "google_rejected",
        }
    }
}

impl std::fmt::Display for GoogleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied => f.write_str("Google sign-in was declined"),
            Self::Transport(text) => write!(f, "Google could not be reached: {text}"),
            Self::Rejected(what) => write!(f, "Google's answer was rejected ({what})"),
        }
    }
}

impl std::error::Error for GoogleError {}

/// A PKCE pair (RFC 7636, S256).
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

/// A fresh PKCE pair: a 64-character random verifier. Fails when the OS
/// random number generator does.
pub fn pkce() -> anyhow::Result<Pkce> {
    let mut bytes = [0_u8; 48];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random number generator: {e}"))?;
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = challenge_of(&verifier);
    Ok(Pkce {
        verifier,
        challenge,
    })
}

/// base64url(SHA-256(verifier)), unpadded.
pub fn challenge_of(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// 32 random bytes as base64url: for `state` and `nonce`.
pub fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    // The OS random source failing means the system cannot provide secrets at all.
    getrandom::fill(&mut bytes).expect("OS random number generator unavailable");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The address Google sends the browser back to, for the callback at `path`:
/// on the admin host (`https`) in split mode, the public host in single
/// mode; locally only on a loopback `host` (Google accepts plain `http`
/// there), else `None`.
pub fn redirect_uri(cfg: &Config, host: Option<&str>, path: &str) -> Option<String> {
    let base = match cfg.mode {
        DeployMode::Split => cfg.admin_host.as_deref().map(|h| format!("https://{h}")),
        DeployMode::Single => cfg.public_host.as_deref().map(|h| format!("https://{h}")),
        DeployMode::Local => host
            .filter(|h| is_loopback_host(h))
            .map(|h| format!("http://{h}")),
    }?;
    Some(format!("{base}{path}"))
}

/// Google's sign-in page: identity only (no refresh token), PKCE and a
/// nonce. `select_account` asks for the account chooser.
pub fn signin_authorize_url(
    ep: &GoogleEndpoints,
    client_id: &str,
    redirect: &str,
    state: &str,
    nonce: &str,
    challenge: &str,
    select_account: bool,
) -> String {
    let mut url = url::Url::parse(&ep.auth).expect("the Google authorize endpoint is a URL");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect)
            .append_pair("response_type", "code")
            .append_pair("scope", "openid email profile")
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("nonce", nonce);
        if select_account {
            q.append_pair("prompt", "select_account");
        }
    }
    url.into()
}

/// Trade the callback's `code` for an ID token and check it (blocking).
/// A network failure, or an answer whose body cannot be read, is
/// `Transport`; a non-2xx answer, a body that is not JSON or an ID token
/// that fails its checks is `Rejected`.
pub fn exchange_for_claims(
    ep: &GoogleEndpoints,
    client: &GoogleClient,
    code: &str,
    verifier: &str,
    redirect: &str,
    nonce: &str,
    now: i64,
) -> Result<IdClaims, GoogleError> {
    let secret = String::from_utf8_lossy(client.client_secret.expose());
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("code_verifier", verifier),
        ("client_id", client.client_id.as_str()),
        ("client_secret", &secret),
        ("redirect_uri", redirect),
    ];
    let response = crate::services::backup::remote::agent()
        .post(&ep.token)
        // ureq's own text names the cause (timeout, refused, TLS), never the form.
        .send_form(form)
        .map_err(|err| GoogleError::Transport(err.to_string()))?;
    if !response.status().is_success() {
        return Err(GoogleError::Rejected("token"));
    }
    let mut text = String::new();
    response
        .into_body()
        .into_reader()
        .take(TOKEN_BODY_MAX)
        .read_to_string(&mut text)
        .map_err(|_| GoogleError::Transport("the token answer could not be read".into()))?;
    let reply: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| GoogleError::Rejected("token"))?;
    let id_token = reply["id_token"]
        .as_str()
        .ok_or(GoogleError::Rejected("id_token"))?;
    let payload = payload_of(id_token).ok_or(GoogleError::Rejected("id_token"))?;
    check_claims(&payload, &client.client_id, nonce, now)
}

/// The decoded payload of a JWT (signature not checked: the token came
/// straight from Google's token endpoint over TLS).
fn payload_of(jwt: &str) -> Option<serde_json::Value> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The checks an ID token's payload must pass: issuer, audience (our
/// client), expiry (with a small skew), the nonce we sent, a subject, and a
/// verified email.
pub fn check_claims(
    payload: &serde_json::Value,
    client_id: &str,
    nonce: &str,
    now: i64,
) -> Result<IdClaims, GoogleError> {
    let text = |key: &str| payload[key].as_str();
    if !matches!(
        text("iss"),
        Some("https://accounts.google.com" | "accounts.google.com")
    ) {
        return Err(GoogleError::Rejected("iss"));
    }
    if text("aud") != Some(client_id) {
        return Err(GoogleError::Rejected("aud"));
    }
    let exp = payload["exp"]
        .as_i64()
        .ok_or(GoogleError::Rejected("exp"))?;
    if now > exp.saturating_add(EXP_SKEW_SECS) {
        return Err(GoogleError::Rejected("exp"));
    }
    if text("nonce") != Some(nonce) {
        return Err(GoogleError::Rejected("nonce"));
    }
    let sub = text("sub")
        .filter(|s| !s.is_empty())
        .ok_or(GoogleError::Rejected("sub"))?;
    let email = text("email")
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .ok_or(GoogleError::Rejected("email"))?;
    // Only a real boolean: Google's own sends one.
    if payload["email_verified"].as_bool() != Some(true) {
        return Err(GoogleError::Rejected("email_verified"));
    }
    let name = text("name")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned);
    Ok(IdClaims {
        sub: sub.to_owned(),
        email,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn claims(over: serde_json::Value) -> serde_json::Value {
        let mut base = json!({
            "iss": "https://accounts.google.com", "aud": "cid", "exp": 2000,
            "nonce": "n1", "sub": "111", "email": "Lan@Gmail.com",
            "email_verified": true, "name": "Nguyễn Lan",
        });
        for (k, v) in over.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    #[test]
    fn accepts_good_claims() {
        let c = check_claims(&claims(json!({})), "cid", "n1", 1000).unwrap();
        assert_eq!(
            (c.sub.as_str(), c.email.as_str(), c.name.as_deref()),
            ("111", "lan@gmail.com", Some("Nguyễn Lan"))
        );
    }

    #[test]
    fn accepts_bare_issuer() {
        assert!(
            check_claims(
                &claims(json!({"iss":"accounts.google.com"})),
                "cid",
                "n1",
                1000
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_each_bad_claim() {
        for over in [
            json!({"iss":"https://evil.test"}),
            json!({"aud":"other"}),
            json!({"exp":900}),
            json!({"nonce":"n2"}),
            json!({"sub":""}),
            json!({"email":""}),
            json!({"email_verified":false}),
            json!({"email_verified":"true"}),
        ] {
            assert!(
                matches!(
                    check_claims(&claims(over.clone()), "cid", "n1", 1000),
                    Err(GoogleError::Rejected(_))
                ),
                "{over}"
            );
        }
    }

    #[test]
    fn exp_allows_60s_skew() {
        assert!(check_claims(&claims(json!({"exp":1000})), "cid", "n1", 1059).is_ok());
        assert!(check_claims(&claims(json!({"exp":1000})), "cid", "n1", 1061).is_err());
    }

    #[test]
    fn authorize_url_has_pkce_nonce_and_no_offline() {
        let ep = GoogleEndpoints::google();
        let parse = |select| {
            let url =
                signin_authorize_url(&ep, "cid", "https://a.example/cb", "st", "no", "ch", select);
            url::Url::parse(&url)
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect::<Vec<(String, String)>>()
        };
        let get = |pairs: &[(String, String)], k: &str| {
            pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
        };
        let plain = parse(false);
        assert_eq!(
            get(&plain, "scope").as_deref(),
            Some("openid email profile")
        );
        assert_eq!(get(&plain, "response_type").as_deref(), Some("code"));
        assert_eq!(
            get(&plain, "code_challenge_method").as_deref(),
            Some("S256")
        );
        assert_eq!(get(&plain, "code_challenge").as_deref(), Some("ch"));
        assert_eq!(get(&plain, "state").as_deref(), Some("st"));
        assert_eq!(get(&plain, "nonce").as_deref(), Some("no"));
        assert_eq!(get(&plain, "access_type"), None);
        assert_eq!(get(&plain, "prompt"), None);
        assert_eq!(
            get(&parse(true), "prompt").as_deref(),
            Some("select_account")
        );
    }

    #[test]
    fn pkce_and_tokens_are_random_and_well_formed() {
        // RFC 7636 appendix B.
        assert_eq!(
            challenge_of("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (a, b) = (pkce().unwrap(), pkce().unwrap());
        assert_ne!(a.verifier, b.verifier);
        assert_eq!(a.challenge, challenge_of(&a.verifier));
        assert!((43..=64).contains(&a.verifier.len()));
        let t = random_token();
        assert_eq!(t.len(), 43);
        assert_ne!(t, random_token());
    }

    #[test]
    fn debug_hides_email_and_name() {
        let c = check_claims(&claims(json!({})), "cid", "n1", 1000).unwrap();
        let text = format!("{c:?}");
        assert!(
            !text.contains("lan@gmail.com") && !text.contains("Lan"),
            "{text}"
        );
    }

    /// One canned HTTP answer on a local port; returns the token URL.
    fn serve_once(status: &'static str, body: String) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            // The form is the last field of the body: read until it is in.
            let mut request = String::new();
            let mut buf = [0_u8; 4096];
            while !request.contains("redirect_uri") {
                let n = sock.read(&mut buf).unwrap();
                assert!(n > 0, "the request ended early");
                request.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(reply.as_bytes()).unwrap();
            request
        });
        (url, handle)
    }

    fn client() -> GoogleClient {
        GoogleClient {
            client_id: "cid".into(),
            client_secret: crate::config::Secret::new("sec-xyz"),
        }
    }

    #[test]
    fn exchange_reads_and_checks_the_id_token() {
        let payload = URL_SAFE_NO_PAD.encode(claims(json!({})).to_string());
        let body = json!({"id_token": format!("h.{payload}.s")}).to_string();
        let (token, server) = serve_once("200 OK", body);
        let ep = GoogleEndpoints {
            auth: String::new(),
            token,
        };
        let c = exchange_for_claims(
            &ep,
            &client(),
            "the-code",
            "the-verifier",
            "http://x/cb",
            "n1",
            1000,
        )
        .unwrap();
        assert_eq!(c.email, "lan@gmail.com");
        let request = server.join().unwrap();
        assert!(
            request.contains("code=the-code") && request.contains("code_verifier=the-verifier")
        );
        // A wrong nonce is refused.
        let body = json!({"id_token": format!("h.{payload}.s")}).to_string();
        let (token, _server) = serve_once("200 OK", body);
        let ep = GoogleEndpoints {
            auth: String::new(),
            token,
        };
        let err = exchange_for_claims(&ep, &client(), "c", "v", "http://x/cb", "other", 1000)
            .unwrap_err();
        assert_eq!(err, GoogleError::Rejected("nonce"));
    }

    #[test]
    fn exchange_maps_failures_without_secrets() {
        let (token, _server) = serve_once("400 Bad Request", r#"{"error":"invalid_grant"}"#.into());
        let ep = GoogleEndpoints {
            auth: String::new(),
            token,
        };
        let err = exchange_for_claims(
            &ep,
            &client(),
            "the-code",
            "the-verifier",
            "http://x/cb",
            "n",
            0,
        )
        .unwrap_err();
        assert_eq!(err, GoogleError::Rejected("token"));
        // Nothing listens: a transport error that does not quote the secrets.
        let ep = GoogleEndpoints {
            auth: String::new(),
            token: "http://127.0.0.1:1/token".into(),
        };
        let err = exchange_for_claims(
            &ep,
            &client(),
            "the-code",
            "the-verifier",
            "http://x/cb",
            "n",
            0,
        )
        .unwrap_err();
        assert!(matches!(err, GoogleError::Transport(_)), "{err:?}");
        let text = err.to_string();
        assert!(
            !text.contains("sec-xyz")
                && !text.contains("the-code")
                && !text.contains("the-verifier")
        );
    }

    #[test]
    fn error_codes() {
        assert_eq!(GoogleError::Denied.code(), "google_denied");
        assert_eq!(
            GoogleError::Transport(String::new()).code(),
            "google_transport"
        );
        assert_eq!(GoogleError::Rejected("x").code(), "google_rejected");
    }
}
