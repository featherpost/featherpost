//! `GET /feed.xml`, `GET /sitemap.xml` and `GET /robots.txt`.

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Timestamp;
use jiff::fmt::rfc2822;

use super::{Request, headers};
use crate::app::AppState;
use crate::config::PORTFOLIO_PATH;
use crate::error::AppError;
use crate::render::xml::Writer;
use crate::services;

/// Posts in the feed.
const FEED_ITEMS: u32 = 20;
/// Characters of the plain text used when a post has no summary.
const DESCRIPTION_CHARS: usize = 300;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/feed.xml", get(feed))
        .route("/sitemap.xml", get(sitemap))
        .route("/robots.txt", get(robots))
}

/// An RFC 2822 date in UTC (`+0000`; a bare timestamp would print `-0000`,
/// "zone unknown") from a stored RFC 3339 timestamp.
fn rfc2822_date(stored: &str) -> Option<String> {
    let ts: Timestamp = stored.parse().ok()?;
    rfc2822::DateTimePrinter::new()
        .zoned_datetime_to_string(&ts.to_zoned_datetime(jiff::tz::TimeZone::UTC))
        .ok()
}

/// An RFC 3339 date in UTC from a stored timestamp.
fn rfc3339_date(stored: &str) -> Option<String> {
    stored.parse::<Timestamp>().ok().map(|ts| ts.to_string())
}

/// The summary, or the first characters of the plain text with every run
/// of whitespace (newlines included) collapsed to one space.
fn description(summary: &str, body_text: &str) -> String {
    if !summary.trim().is_empty() {
        return summary.to_string();
    }
    let mut out = String::new();
    for word in body_text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() >= DESCRIPTION_CHARS {
            break;
        }
    }
    // Cut at the limit; the cut may leave a trailing space.
    let cut: String = out.chars().take(DESCRIPTION_CHARS).collect();
    cut.trim_end().to_string()
}

/// `html` with `href`/`src` values that start with `/` or `#` made absolute
/// (feed readers have no base URL): `/x` becomes `{base}/x`, `#x` becomes
/// `{post_url}#x`. `render::doc` emits these attributes double-quoted only.
fn absolutize(html: &str, base: &str, post_url: &str) -> String {
    let mut out = String::with_capacity(html.len() + 64);
    let mut rest = html;
    while let Some(at) = rest.find('=') {
        let (head, tail) = rest.split_at(at);
        out.push_str(head);
        let is_url_attr = head.ends_with(" href") || head.ends_with(" src");
        let value = tail.strip_prefix("=\"");
        match value {
            Some(v) if is_url_attr && v.starts_with('/') && !v.starts_with("//") => {
                out.push_str("=\"");
                out.push_str(base);
                rest = v;
            }
            Some(v) if is_url_attr && v.starts_with('#') => {
                out.push_str("=\"");
                out.push_str(post_url);
                rest = v;
            }
            _ => {
                out.push('=');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

async fn feed(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    match render_feed(&state, &req_headers).await {
        Ok(res) => res,
        Err(err) => err.into_response(),
    }
}

async fn render_feed(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    let req = Request::load(state, req_headers).await?;
    let posts = services::posts::latest_for_feed(&state.db, FEED_ITEMS).await?;
    let last_change = services::posts::last_change(&state.db).await?;
    let base = &req.base;

    let mut xml = Writer::new();
    xml.open(
        "rss",
        &[
            ("version", "2.0"),
            ("xmlns:content", "http://purl.org/rss/1.0/modules/content/"),
            ("xmlns:atom", "http://www.w3.org/2005/Atom"),
        ],
    );
    xml.open("channel", &[]);
    xml.text("title", &req.site.title);
    xml.text("link", &format!("{base}/"));
    let channel_description = if req.site.description.trim().is_empty() {
        &req.site.title
    } else {
        &req.site.description
    };
    xml.text("description", channel_description);
    xml.text("language", req.site.language.code());
    if let Some(date) = last_change.as_deref().and_then(rfc2822_date) {
        xml.text("lastBuildDate", &date);
    }
    xml.empty(
        "atom:link",
        &[
            ("href", &format!("{base}/feed.xml")),
            ("rel", "self"),
            ("type", "application/rss+xml"),
        ],
    );
    for post in &posts {
        let link = format!("{base}/posts/{}", post.slug);
        xml.open("item", &[]);
        xml.text("title", &post.title);
        xml.text("link", &link);
        xml.text_with("guid", &[("isPermaLink", "true")], &link);
        if let Some(date) = rfc2822_date(&post.published_at) {
            xml.text("pubDate", &date);
        }
        for tag in &post.tags {
            xml.text("category", &tag.name);
        }
        // For an HTML post `body_text` is its excerpt.
        xml.text("description", &description(&post.summary, &post.body_text));
        // An HTML post has no body a feed reader could show (its page runs
        // in a frame on the blog): the description and the link stand in.
        if post.html.is_none() {
            xml.cdata("content:encoded", &absolutize(&post.body_html, base, &link));
        }
        xml.close("item");
    }
    xml.close("channel");
    xml.close("rss");
    Ok(headers::document(
        req_headers,
        "application/rss+xml; charset=utf-8",
        xml.finish(),
    ))
}

async fn sitemap(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    match render_sitemap(&state, &req_headers).await {
        Ok(res) => res,
        Err(err) => err.into_response(),
    }
}

async fn render_sitemap(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    let req = Request::load(state, req_headers).await?;
    let tags = services::tags::published_with_counts(&state.db).await?;
    let posts = services::posts::sitemap_entries(&state.db).await?;
    let base = &req.base;

    let mut xml = Writer::new();
    xml.open(
        "urlset",
        &[("xmlns", "http://www.sitemaps.org/schemas/sitemap/0.9")],
    );
    let mut url = |loc: String, lastmod: Option<String>| {
        xml.open("url", &[]);
        xml.text("loc", &loc);
        if let Some(date) = lastmod {
            xml.text("lastmod", &date);
        }
        xml.close("url");
    };
    url(format!("{base}/"), None);
    url(format!("{base}/tags"), None);
    if req.about_published {
        url(format!("{base}{}", super::about::PATH), None);
    }
    // Only as a page of the blog, and not when the owner keeps it out of the
    // menu. A sitemap does not list another domain.
    if req.portfolio_url.is_some() && state.cfg.portfolio_on_blog() {
        url(format!("{base}{PORTFOLIO_PATH}"), None);
    }
    for tag in &tags {
        url(format!("{base}/tags/{}", tag.slug), None);
    }
    for post in &posts {
        url(
            format!("{base}/posts/{}", post.slug),
            rfc3339_date(&post.updated_at),
        );
    }
    xml.close("urlset");
    Ok(headers::document(
        req_headers,
        "application/xml; charset=utf-8",
        xml.finish(),
    ))
}

async fn robots(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    match Request::load(&state, &req_headers).await {
        Ok(req) => headers::document(
            &req_headers,
            "text/plain; charset=utf-8",
            format!(
                "User-agent: *\nAllow: /\nDisallow: /search\nDisallow: /preview/\nSitemap: {}/sitemap.xml\n",
                req.base
            ),
        ),
        Err(err) => err.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_dates_are_utc_not_an_unknown_zone() {
        // RFC 2822 §3.3: `-0000` means the zone is unknown; ours is UTC.
        assert_eq!(
            rfc2822_date("2026-12-13T07:05:09Z").as_deref(),
            Some("Sun, 13 Dec 2026 07:05:09 +0000")
        );
    }

    #[test]
    fn description_prefers_the_summary() {
        assert_eq!(description("  Mine ", "body"), "  Mine ");
    }

    #[test]
    fn description_fallback_collapses_whitespace_and_trims() {
        assert_eq!(
            description("", "\n First line\n\n  second\t\tline \n"),
            "First line second line"
        );
        assert_eq!(description("  ", ""), "");
    }

    #[test]
    fn description_fallback_is_cut_at_the_limit() {
        let text = "word ".repeat(200);
        let out = description("", &text);
        assert!(out.chars().count() <= DESCRIPTION_CHARS);
        assert!(!out.ends_with(' '));
        assert!(out.starts_with("word word"));
    }
}
