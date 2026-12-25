//! Session and CSRF cookies, the theme preview cookie and the reader's
//! light/dark choice. `split` and
//! `single` mode use `__Host-` cookies for the session and CSRF (HTTPS,
//! bound to the exact host); `local` mode runs on plain HTTP and cannot use
//! `Secure` cookies. The theme preview cookie keeps one name in every mode,
//! with the same flags: host-only, `Path=/`, `HttpOnly`, `Secure` outside
//! `local` mode.

use axum::http::{HeaderMap, HeaderValue, header};

use crate::config::DeployMode;
use fp_theme::color_scheme::ColorScheme;

/// Cookie names for one deployment mode.
pub(crate) struct CookieNames {
    pub session: &'static str,
    pub csrf: &'static str,
}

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

pub(crate) fn csrf_cookie(mode: DeployMode, value: &str) -> HeaderValue {
    // Kept as long as a session, so a browser restart does not turn the
    // next form submission into a 403.
    build(
        mode,
        names(mode).csrf,
        value,
        &format!("SameSite=Strict; Max-Age={SESSION_MAX_AGE}"),
    )
}

/// The cookie holding a theme preview token on the public host.
pub(crate) const THEME_PREVIEW: &str = "fp_theme_preview";

/// The theme preview cookie holding `token`, kept for `max_age` seconds
/// (what remains of the token's life).
pub(crate) fn theme_preview_cookie(mode: DeployMode, token: &str, max_age: i64) -> HeaderValue {
    build(
        mode,
        THEME_PREVIEW,
        token,
        &format!("SameSite=Lax; Max-Age={}", max_age.max(0)),
    )
}

pub(crate) fn clear_theme_preview_cookie(mode: DeployMode) -> HeaderValue {
    build(mode, THEME_PREVIEW, "", "SameSite=Lax; Max-Age=0")
}

/// The cookie holding a reader's choice of a light or dark page: the word
/// `light` or `dark`, nothing about the reader. Readable by nobody but the
/// public pages, which render by it.
pub(crate) const COLOR_SCHEME: &str = "fp_color_scheme";
/// A year, counted from the last press of the button.
const COLOR_SCHEME_MAX_AGE: u32 = 365 * 24 * 60 * 60;

pub(crate) fn color_scheme_cookie(mode: DeployMode, scheme: ColorScheme) -> HeaderValue {
    build(
        mode,
        COLOR_SCHEME,
        scheme.code(),
        &format!("SameSite=Lax; Max-Age={COLOR_SCHEME_MAX_AGE}"),
    )
}

/// The cookie holding the signed state of a Google Drive connect, from
/// "Connect" to Google's redirect back (`SameSite=Lax`: that redirect is a
/// top-level navigation from Google). Sent only to the Drive routes.
pub(crate) const DRIVE_OAUTH: &str = "fp_drive_oauth";
const DRIVE_OAUTH_PATH: &str = "/admin/settings/backup/drive";

/// The Drive connect cookie holding `value`, kept for `max_age` seconds.
pub(crate) fn drive_oauth_cookie(mode: DeployMode, value: &str, max_age: i64) -> HeaderValue {
    build_at(
        mode,
        DRIVE_OAUTH,
        value,
        DRIVE_OAUTH_PATH,
        &format!("SameSite=Lax; Max-Age={}", max_age.max(0)),
    )
}

pub(crate) fn clear_drive_oauth_cookie(mode: DeployMode) -> HeaderValue {
    build_at(
        mode,
        DRIVE_OAUTH,
        "",
        DRIVE_OAUTH_PATH,
        "SameSite=Lax; Max-Age=0",
    )
}

/// The cookie holding the signed state of a Google sign-in, from its start
/// to Google's redirect back (`SameSite=Lax`: that redirect is a top-level
/// navigation from Google). Sent only to `/admin/auth/google…`.
pub(crate) const GOOGLE_FLOW: &str = "fp_google_flow";
const GOOGLE_FLOW_PATH: &str = "/admin/auth/google";

/// The Google flow cookie holding `value`, kept for `max_age` seconds.
pub(crate) fn google_flow_cookie(mode: DeployMode, value: &str, max_age: i64) -> HeaderValue {
    build_at(
        mode,
        GOOGLE_FLOW,
        value,
        GOOGLE_FLOW_PATH,
        &format!("SameSite=Lax; Max-Age={}", max_age.max(0)),
    )
}

pub(crate) fn clear_google_flow_cookie(mode: DeployMode) -> HeaderValue {
    build_at(
        mode,
        GOOGLE_FLOW,
        "",
        GOOGLE_FLOW_PATH,
        "SameSite=Lax; Max-Age=0",
    )
}

/// The cookie holding a signed invite setup (after Google confirmed the
/// invited address), sent only to the invite pages. `SameSite=Lax`: it is
/// set on a redirect chain that began at Google, and a browser withholds a
/// `Strict` cookie on the navigation that ends it.
pub(crate) const INVITE_SETUP: &str = "fp_invite_setup";
const INVITE_SETUP_PATH: &str = "/admin/invite/";

/// The invite setup cookie holding `value`, kept for `max_age` seconds.
pub(crate) fn invite_setup_cookie(mode: DeployMode, value: &str, max_age: i64) -> HeaderValue {
    build_at(
        mode,
        INVITE_SETUP,
        value,
        INVITE_SETUP_PATH,
        &format!("SameSite=Lax; Max-Age={}", max_age.max(0)),
    )
}

pub(crate) fn clear_invite_setup_cookie(mode: DeployMode) -> HeaderValue {
    build_at(
        mode,
        INVITE_SETUP,
        "",
        INVITE_SETUP_PATH,
        "SameSite=Lax; Max-Age=0",
    )
}

/// The cookie holding a signed Google notice: what the Google callback
/// redirects with, read once by the sign-in page or the invite page.
/// `SameSite=Lax` for the same reason as the setup cookie.
pub(crate) const GOOGLE_NOTICE: &str = "fp_google_notice";
const GOOGLE_NOTICE_PATH: &str = "/admin/";

/// The Google notice cookie holding `value`, kept for `max_age` seconds.
pub(crate) fn google_notice_cookie(mode: DeployMode, value: &str, max_age: i64) -> HeaderValue {
    build_at(
        mode,
        GOOGLE_NOTICE,
        value,
        GOOGLE_NOTICE_PATH,
        &format!("SameSite=Lax; Max-Age={}", max_age.max(0)),
    )
}

pub(crate) fn clear_google_notice_cookie(mode: DeployMode) -> HeaderValue {
    build_at(
        mode,
        GOOGLE_NOTICE,
        "",
        GOOGLE_NOTICE_PATH,
        "SameSite=Lax; Max-Age=0",
    )
}

fn build(mode: DeployMode, name: &str, value: &str, extra: &str) -> HeaderValue {
    build_at(mode, name, value, "/", extra)
}

fn build_at(mode: DeployMode, name: &str, value: &str, path: &str, extra: &str) -> HeaderValue {
    let secure = if mode == DeployMode::Local {
        ""
    } else {
        "; Secure"
    };
    let cookie = format!("{name}={value}; Path={path}; HttpOnly{secure}; {extra}");
    // Names, hex values, base64url values, verified preview tokens and
    // fixed attributes are always valid header bytes.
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

    #[test]
    fn google_cookies_are_scoped() {
        let flow = google_flow_cookie(DeployMode::Split, "v.t", 600);
        assert_eq!(
            flow.to_str().unwrap(),
            "fp_google_flow=v.t; Path=/admin/auth/google; HttpOnly; Secure; SameSite=Lax; Max-Age=600"
        );
        let setup = invite_setup_cookie(DeployMode::Local, "v.t", 600);
        assert_eq!(
            setup.to_str().unwrap(),
            "fp_invite_setup=v.t; Path=/admin/invite/; HttpOnly; SameSite=Lax; Max-Age=600"
        );
        assert!(
            clear_google_flow_cookie(DeployMode::Local)
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert!(
            clear_invite_setup_cookie(DeployMode::Local)
                .to_str()
                .unwrap()
                .contains("Path=/admin/invite/; HttpOnly; SameSite=Lax; Max-Age=0")
        );
    }

    #[test]
    fn color_scheme_cookie_flags() {
        let c = color_scheme_cookie(DeployMode::Split, ColorScheme::Dark);
        assert_eq!(
            c.to_str().unwrap(),
            "fp_color_scheme=dark; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=31536000"
        );
    }

    #[test]
    fn theme_preview_cookie_flags() {
        let c = theme_preview_cookie(DeployMode::Single, "t.default.1.x", 1800);
        assert_eq!(
            c.to_str().unwrap(),
            "fp_theme_preview=t.default.1.x; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=1800"
        );
        let cleared = clear_theme_preview_cookie(DeployMode::Local);
        assert_eq!(
            cleared.to_str().unwrap(),
            "fp_theme_preview=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
        );
    }
}
