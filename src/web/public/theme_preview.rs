//! Theme preview on the public site (docs/security.md §4.2): a browser that
//! holds a valid `fp_theme_preview` cookie sees every public page in that
//! theme, with a banner, while everyone else keeps the active theme.
//!
//! [`layer`] wraps the public routes. With a valid cookie it runs the rest
//! of the request inside a task-local scope holding the preview theme:
//! [`current`] reads it, so `Request::load` renders with that theme (and its
//! saved options) and the page cache neither reads nor writes. The response
//! gets `Cache-Control: no-store`, `X-Robots-Tag: noindex`, no `ETag`, and
//! HTML pages the banner. An invalid, expired or tampered cookie, or one
//! naming a theme that is gone or no longer loads, is ignored and cleared.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::extract::{Request as HttpRequest, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

use super::{about_print, headers};
use crate::app::AppState;
use crate::render::xml::escape_text;
use crate::security::preview;
use crate::services;
use crate::web::cookies;
use fp_theme::SiteLanguage;
use fp_theme::Theme;

tokio::task_local! {
    static PREVIEW: Arc<Theme>;
}

/// The preview theme of the current request, when it carries a valid
/// preview cookie (only inside [`layer`]).
pub(super) fn current() -> Option<Arc<Theme>> {
    PREVIEW.try_with(Arc::clone).ok()
}

/// What a preview token in a request names.
pub(crate) enum Resolved {
    /// A valid token for a theme that is installed and loads.
    Theme { theme: Arc<Theme>, expires_at: i64 },
    /// Expired, tampered, or naming no loadable theme.
    Invalid,
}

/// Verify `token` and load the theme it names (see
/// [`services::themes::load_preview`]). `Err` only for a failure to read
/// the database.
pub(crate) async fn resolve(
    state: &AppState,
    token: &str,
) -> Result<Resolved, services::ServiceError> {
    let now = jiff::Timestamp::now().as_second();
    let Some(token) = preview::verify_theme(&state.preview_key, token, now) else {
        return Ok(Resolved::Invalid);
    };
    // Started before the last activation: activating a theme ends every
    // preview, so the page shows the theme just chosen.
    let started_at = token.expires_at - preview::PREVIEW_TTL_SECS;
    if started_at < state.theme_switched_at.load(Ordering::Relaxed) {
        return Ok(Resolved::Invalid);
    }
    Ok(
        match services::themes::load_preview(&state.theme_parts(), &token.key).await? {
            Some(theme) => Resolved::Theme {
                theme,
                expires_at: token.expires_at,
            },
            None => Resolved::Invalid,
        },
    )
}

/// The middleware on the public routes (see the module documentation).
/// Theme assets, site images, fonts and the About page's print version do not
/// depend on the theme choice and keep their own caching, so they pass through
/// untouched.
pub(super) async fn layer(State(state): State<AppState>, req: HttpRequest, next: Next) -> Response {
    let path = req.uri().path();
    let passthrough = path.starts_with("/assets/")
        || path.starts_with("/site-image/")
        || path.starts_with("/fonts/")
        || path == about_print::PATH;
    let token = cookies::read(req.headers(), cookies::THEME_PREVIEW);
    let (Some(token), false) = (token, passthrough) else {
        return next.run(req).await;
    };
    let theme = match resolve(&state, &token).await {
        Ok(Resolved::Theme { theme, .. }) => theme,
        Ok(Resolved::Invalid) => {
            let mut res = next.run(req).await;
            res.headers_mut().append(
                header::SET_COOKIE,
                cookies::clear_theme_preview_cookie(state.cfg.mode),
            );
            return res;
        }
        Err(err) => {
            // The database failed: the page would fail as well.
            tracing::warn!(error = ?err, "cannot check the theme preview cookie");
            return next.run(req).await;
        }
    };

    let mut req = req;
    // The browser's copy of the normal page must not answer for the preview.
    req.headers_mut().remove(header::IF_NONE_MATCH);
    let res = PREVIEW.scope(theme.clone(), next.run(req)).await;
    finish(&state, &theme, res).await
}

/// The preview headers, and the banner on HTML pages.
async fn finish(state: &AppState, theme: &Theme, res: Response) -> Response {
    let (mut parts, body) = res.into_parts();
    set_preview_headers(&mut parts.headers);
    let html = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html"));
    if !html {
        return Response::from_parts(parts, body);
    }
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return headers::internal_error();
    };
    let language = match services::settings::site(&state.db).await {
        Ok(site) => site.language,
        Err(_) => SiteLanguage::En,
    };
    let page = inject_banner(
        &String::from_utf8_lossy(&bytes),
        &banner(language, theme.name(), theme.version()),
    );
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(page))
}

fn set_preview_headers(headers: &mut HeaderMap) {
    headers.remove(header::ETAG);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex"),
    );
}

/// The banner: a fixed bar with inline styles (the public policy allows
/// inline styles; themes ship no script, and neither does the banner).
fn banner(language: SiteLanguage, name: &str, version: &str) -> String {
    let (label, exit) = match language {
        SiteLanguage::En => ("Previewing theme", "Exit preview"),
        SiteLanguage::Vi => ("Đang xem trước theme", "Thoát xem trước"),
    };
    format!(
        "<div style=\"position:fixed;left:0;right:0;bottom:0;z-index:2147483647;\
display:flex;flex-wrap:wrap;gap:.25em 1em;justify-content:center;align-items:center;\
padding:.5em 1em;background:#15171c;color:#fff;font:14px/1.4 system-ui,sans-serif\">\
<span>{label} {name} {version}</span>\
<a href=\"/preview/theme/exit\" style=\"color:#fff;text-decoration:underline\">{exit}</a>\
</div>",
        name = escape_text(name),
        version = escape_text(version),
    )
}

/// `html` with `banner` right after the `>` of the first `<body` tag (ASCII
/// case-insensitive; a `>` inside a quoted attribute value would end it
/// early, which only moves the banner). Without a body tag the banner goes
/// first.
fn inject_banner(html: &str, banner: &str) -> String {
    let open = html
        .as_bytes()
        .windows(5)
        .position(|w| w.eq_ignore_ascii_case(b"<body"))
        .and_then(|start| html[start..].find('>').map(|end| start + end + 1));
    match open {
        Some(at) => format!("{}{banner}{}", &html[..at], &html[at..]),
        None => format!("{banner}{html}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_goes_after_the_opening_body_tag() {
        assert_eq!(
            inject_banner("<html><BODY class=\"x\"><p>a</p></body>", "[B]"),
            "<html><BODY class=\"x\">[B]<p>a</p></body>"
        );
        assert_eq!(inject_banner("<body>x", "[B]"), "<body>[B]x");
        assert_eq!(inject_banner("<p>no body</p>", "[B]"), "[B]<p>no body</p>");
        assert_eq!(inject_banner("<body", "[B]"), "[B]<body");
        assert_eq!(inject_banner("é<Body>", "[B]"), "é<Body>[B]");
    }

    #[test]
    fn banner_is_localised_and_escaped() {
        let en = banner(SiteLanguage::En, "paper", "1.0.0");
        assert!(en.contains("Previewing theme paper 1.0.0"), "{en}");
        assert!(en.contains("Exit preview"));
        assert!(en.contains("href=\"/preview/theme/exit\""));
        assert!(!en.contains("<script"));
        let vi = banner(SiteLanguage::Vi, "paper", "1.0.0");
        assert!(vi.contains("Đang xem trước theme paper 1.0.0"), "{vi}");
        assert!(vi.contains("Thoát xem trước"));
        let odd = banner(SiteLanguage::En, "<b>", "&");
        assert!(odd.contains("&lt;b&gt; &amp;"), "{odd}");
    }
}
