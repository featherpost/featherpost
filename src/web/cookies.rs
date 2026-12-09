//! Session and CSRF cookies. `split` and `single` mode use `__Host-` cookies
//! (HTTPS, bound to the exact host); `local` mode runs on plain HTTP and
//! cannot use `Secure` cookies.

use axum::http::{HeaderMap, HeaderValue, header};

use crate::config::DeployMode;

/// Cookie names for one deployment mode.
pub(crate) struct CookieNames {
    pub session: &'static str,
    pub csrf: &'static str,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used by the setup and sign-in pages, added next")
)]
const SESSION_MAX_AGE: u32 = 30 * 24 * 60 * 60;

pub(crate) fn names(mode: DeployMode) -> CookieNames {
    match mode {
        DeployMode::Local => CookieNames {
            session: "fp_session",
            csrf: "fp_csrf",
        },
        DeployMode::Split | DeployMode::Single => CookieNames {
            session: "__Host-session",
            csrf: "__Host-csrf",
        },
    }
}

/// The value of cookie `name` in the request, if present and non-empty.
pub(crate) fn read(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, v)| *k == name && !v.is_empty())
        .map(|(_, v)| v.to_string())
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used by the setup and sign-in pages, added next")
)]
pub(crate) fn session_cookie(mode: DeployMode, value: &str) -> HeaderValue {
    build(
        mode,
        names(mode).session,
        value,
        &format!("SameSite=Lax; Max-Age={SESSION_MAX_AGE}"),
    )
}

pub(crate) fn clear_session_cookie(mode: DeployMode) -> HeaderValue {
    build(mode, names(mode).session, "", "SameSite=Lax; Max-Age=0")
}

#[expect(dead_code, reason = "used by the setup and sign-in pages, added next")]
pub(crate) fn csrf_cookie(mode: DeployMode, value: &str) -> HeaderValue {
    build(mode, names(mode).csrf, value, "SameSite=Strict")
}

fn build(mode: DeployMode, name: &str, value: &str, extra: &str) -> HeaderValue {
    let secure = if mode == DeployMode::Local {
        ""
    } else {
        "; Secure"
    };
    let cookie = format!("{name}={value}; Path=/; HttpOnly{secure}; {extra}");
    // Names, hex values and fixed attributes are always valid header bytes.
    HeaderValue::from_str(&cookie).expect("cookie built from ASCII parts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cookie_among_others() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; fp_session=abc; b=2".parse().unwrap());
        assert_eq!(read(&h, "fp_session").as_deref(), Some("abc"));
        assert_eq!(read(&h, "missing"), None);
    }

    #[test]
    fn host_cookies_are_secure() {
        let c = session_cookie(DeployMode::Split, "v");
        let c = c.to_str().unwrap();
        assert!(c.starts_with("__Host-session=v; Path=/; HttpOnly; Secure; SameSite=Lax"));
        assert!(!c.contains("Domain"));
        let local = session_cookie(DeployMode::Local, "v");
        assert!(!local.to_str().unwrap().contains("Secure"));
    }
}
