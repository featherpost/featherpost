//! Counting page views: which opened pages count and where the reader came
//! from. Only sums leave this module (`services::views`); the headers read
//! here are never stored or logged.

use axum::extract::{Request as HttpRequest, State};
use axum::http::{HeaderMap, Method, Uri, header};
use axum::middleware::Next;
use axum::response::Response;

use super::theme_preview;
use crate::app::{AppState, request_host};
use crate::config::Config;
use crate::page_cache::View;
use crate::web::cookies;

/// Parts of a User-Agent (lower case) that name a program, among those that
/// call themselves a browser.
const BOTS: [&str; 9] = [
    "bot",
    "crawl",
    "spider",
    "slurp",
    "facebookexternalhit",
    "headless",
    "lighthouse",
    "web preview",
    "pingdom",
];

/// Longest referrer host kept.
const MAX_HOST: usize = 100;

/// Count the request when its answer is marked as a view
/// ([`super::headers::counted`]) and a reader opened it. Wraps the page
/// cache, so a page served from it, or answered `304`, counts too.
pub(super) async fn count(State(state): State<AppState>, req: HttpRequest, next: Next) -> Response {
    let counts = req.method() == Method::GET
        && theme_preview::current().is_none()
        && opened_by_reader(&state.cfg, req.headers());
    if !counts {
        return next.run(req).await;
    }
    let own = request_host(&req);
    let referrer =
        referrer_host(req.headers()).filter(|host| !is_own_host(&state.cfg, own.as_deref(), host));
    let res = next.run(req).await;
    if let Some(view) = res.extensions().get::<View>() {
        state.views.record(view.post_id, referrer.as_deref());
    }
    res
}

/// Whether a person opened the page in a browser tab: not a bot, a
/// prefetch or a frame, and not someone who works on the blog. Those are
/// known by their session cookie where the admin shares the blog's host; in
/// split mode the blog never sees it, so there only pages opened from a
/// link in the admin are left out.
fn opened_by_reader(cfg: &Config, headers: &HeaderMap) -> bool {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let prefetch = ["sec-purpose", "purpose"]
        .iter()
        .any(|name| text(name).is_some_and(|v| v.contains("prefetch")));
    let framed = text("sec-fetch-dest").is_some_and(|dest| dest != "document");
    let signed_in = cookies::read(headers, cookies::names(cfg.mode).session).is_some();
    let from_admin = cfg.public_host != cfg.admin_host
        && cfg.admin_host.is_some()
        && referrer_host(headers) == cfg.admin_host.as_deref().map(bare_host);
    !(prefetch || framed || signed_in || from_admin)
        && !is_bot(text(header::USER_AGENT.as_str()).unwrap_or_default())
}

/// Whether a User-Agent is not a browser's. Every browser's starts with
/// `Mozilla/` (old Opera: `Opera/`); command-line tools and link previews
/// of chat apps mostly do not.
fn is_bot(user_agent: &str) -> bool {
    if !user_agent.starts_with("Mozilla/") && !user_agent.starts_with("Opera/") {
        return true;
    }
    // CUBOT is a phone brand.
    let name = user_agent.to_ascii_lowercase().replace("cubot", "");
    BOTS.iter().any(|bot| name.contains(bot))
}

/// The host of an `http(s)` `Referer`, as [`bare_host`] writes it; `None`
/// for anything that does not look like a public host name.
fn referrer_host(headers: &HeaderMap) -> Option<String> {
    let uri: Uri = headers.get(header::REFERER)?.to_str().ok()?.parse().ok()?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return None;
    }
    let host = bare_host(uri.host()?);
    let valid = host.len() <= MAX_HOST
        && host.contains('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    valid.then_some(host)
}

/// Lower case, without a port and a leading `www.`.
fn bare_host(host: &str) -> String {
    let host = host.trim().to_ascii_lowercase();
    let host = host.split(':').next().unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

/// Whether `host` is the blog itself: a reader moving between its pages.
fn is_own_host(cfg: &Config, request_host: Option<&str>, host: &str) -> bool {
    [
        request_host,
        cfg.public_host.as_deref(),
        cfg.admin_host.as_deref(),
        cfg.pages_host.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|own| bare_host(own) == host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn bots_are_recognised() {
        for browser in [
            "Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.0 Mobile/15E148 Safari/604.1",
            "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0",
            "Mozilla/5.0 (Linux; Android 13; CUBOT P80) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Mobile Safari/537.36",
            "Opera/9.80 (Windows NT 6.1) Presto/2.12 Version/12.16",
        ] {
            assert!(!is_bot(browser), "{browser}");
        }
        for bot in [
            "",
            "curl/8.7.1",
            "WhatsApp/2.23.20.0",
            "facebookexternalhit/1.1",
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            "Mozilla/5.0 (compatible; Yahoo! Slurp)",
            "Mozilla/5.0 (Linux; CUBOT) (compatible; AhrefsBot/7.0)",
            "Mozilla/5.0 (X11; Linux x86_64) HeadlessChrome/140.0 Safari/537.36",
        ] {
            assert!(is_bot(bot), "{bot}");
        }
    }

    #[test]
    fn referrer_hosts_are_cleaned() {
        let host = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::REFERER, HeaderValue::from_str(value).unwrap());
            referrer_host(&headers)
        };
        assert_eq!(host("https://WWW.Google.com/"), Some("google.com".into()));
        assert_eq!(
            host("http://forum.example:8080/t/1?q=secret"),
            Some("forum.example".into())
        );
        let long = format!("https://{}.example/", "a".repeat(MAX_HOST));
        for bad in [
            "",
            "about:blank",
            "/posts",
            "android-app://com.example.app/",
            "https://localhost/",
            "https://[::1]/",
            "https://a_b.example/",
            &long,
        ] {
            assert_eq!(host(bad), None, "{bad}");
        }
        assert_eq!(referrer_host(&HeaderMap::new()), None);
    }
}
