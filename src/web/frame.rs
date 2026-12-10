//! How the public site shows an HTML post: an iframe pointing at the pages
//! origin (`web::pages`), never with `allow-same-origin`.
//!
//! - Embedded: the theme's `post.html` prints [`embedded_html`] as
//!   `post.body_html`: the frame and one fixed inline listener that sets the
//!   frame's height from the `{ featherpost: "height", value }` messages the
//!   injected `resize.js` posts. The page's policy allows exactly that
//!   script by its hash ([`listener_hash`]) and frames from the pages
//!   origin ([`extend_csp`]).
//! - Full screen: [`fullscreen_page`], a bare server-built page (no theme)
//!   with a thin bar back to the blog and the frame filling the rest. It
//!   needs no script: the frame is as tall as the window.

use std::sync::LazyLock;

use base64::Engine;
use sha2::{Digest, Sha256};

use crate::config::{Config, DeployMode};
use crate::render::xml::{escape_attr, escape_text};

/// The parent-side listener, inserted verbatim between `<script>` and
/// `</script>` right after the frame's `<div>`. It finds its frame through
/// `document.currentScript`, accepts only messages whose source is that
/// frame's window and whose data is `{ featherpost: "height", value }` with
/// a finite number, and clamps the height to 300–20 000 px.
pub const LISTENER_JS: &str = r#"(function(){var s=document.currentScript,d=s&&s.previousElementSibling,f=d&&d.querySelector("iframe");if(!f)return;window.addEventListener("message",function(event){var m=event.data;if(event.source!==f.contentWindow||!m||m.featherpost!=="height"||typeof m.value!=="number"||!isFinite(m.value))return;f.style.height=Math.round(Math.min(20000,Math.max(300,m.value)))+"px";});})();"#;

static LISTENER_HASH: LazyLock<String> = LazyLock::new(|| {
    let digest = Sha256::digest(LISTENER_JS.as_bytes());
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
});

/// The CSP source of [`LISTENER_JS`]: `'sha256-…'`, computed once.
pub fn listener_hash() -> &'static str {
    &LISTENER_HASH
}

/// What `frame-src` must allow for HTML posts: `https://{PAGES_HOST}` in
/// `split` mode, `'self'` (the `/p/` paths) otherwise.
pub fn frame_source(cfg: &Config) -> String {
    match (cfg.mode, cfg.pages_host.as_deref()) {
        (DeployMode::Split, Some(host)) => format!("https://{host}"),
        _ => "'self'".to_string(),
    }
}

/// The sandbox of every HTML post frame: scripts, popups and forms, but
/// never `allow-same-origin`.
const SANDBOX: &str = "allow-scripts allow-popups allow-forms";

/// `post.body_html` of an embedded HTML post: the frame (default height
/// from the theme's `.fp-html-frame iframe` rule) and the listener.
pub fn embedded_html(src: &str, title: &str) -> String {
    format!(
        "<div class=\"fp-html-frame\"><iframe src=\"{}\" sandbox=\"{SANDBOX}\" loading=\"lazy\" \
         referrerpolicy=\"no-referrer\" title=\"{}\"></iframe></div><script>{LISTENER_JS}</script>",
        escape_attr(src),
        escape_attr(title)
    )
}

/// `base` with `frame_source` added to its `frame-src` (or a new
/// `frame-src` when it has none) and, when `script` is given, `script-src`
/// set to it; every other directive is unchanged.
pub fn extend_csp(base: &str, frame_source: &str, script: Option<&str>) -> String {
    let mut directives: Vec<String> = base.split("; ").map(str::to_string).collect();
    match directives.iter_mut().find(|d| d.starts_with("frame-src ")) {
        Some(frame) => {
            frame.push(' ');
            frame.push_str(frame_source);
        }
        None => directives.push(format!("frame-src {frame_source}")),
    }
    if let Some(script) = script {
        let value = format!("script-src {script}");
        match directives.iter_mut().find(|d| d.starts_with("script-src ")) {
            Some(existing) => *existing = value,
            None => directives.push(value),
        }
    }
    directives.join("; ")
}

/// The bare page of a full-screen HTML post: a 40 px bar with the site
/// title (a link home) and the post title, and the frame filling the rest
/// of the window. Inline styles only, no script.
pub fn fullscreen_page(language: &str, site_title: &str, post_title: &str, src: &str) -> String {
    let site = escape_text(site_title);
    let post = escape_text(post_title);
    format!(
        "<!doctype html>\n<html lang=\"{lang}\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{post}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n\
         <header class=\"fp-bar\"><a class=\"fp-site\" href=\"/\">{site}</a>\
         <span class=\"fp-title\">{post}</span></header>\n\
         <iframe src=\"{src}\" sandbox=\"{SANDBOX}\" referrerpolicy=\"no-referrer\" \
         title=\"{title}\"></iframe>\n</body>\n</html>\n",
        lang = escape_attr(language),
        src = escape_attr(src),
        title = escape_attr(post_title),
    )
}

/// The full-screen page's styles: a 40 px bar, the frame below it.
const STYLE: &str = "html,body{margin:0;height:100%}\
body{display:flex;flex-direction:column;background:#fff;color:#15171c;\
font:14px/1.4 system-ui,-apple-system,\"Segoe UI\",sans-serif}\
.fp-bar{flex:0 0 40px;height:40px;box-sizing:border-box;display:flex;align-items:center;gap:12px;\
padding:0 16px;border-bottom:1px solid #e3e5e8;white-space:nowrap;overflow:hidden}\
.fp-site{color:inherit;font-weight:600;text-decoration:none}\
.fp-site:hover,.fp-site:focus-visible{text-decoration:underline}\
.fp-title{overflow:hidden;text-overflow:ellipsis;color:#5b616b}\
iframe{flex:1 1 auto;width:100%;min-height:0;border:0;display:block}\
@media (prefers-color-scheme:dark){body{background:#15171c;color:#f2f3f5}\
.fp-bar{border-color:#2c3038}.fp-title{color:#a3a9b3}}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_is_of_the_exact_listener_bytes() {
        let digest = Sha256::digest(LISTENER_JS.as_bytes());
        let b64 = base64::engine::general_purpose::STANDARD.encode(digest);
        assert_eq!(listener_hash(), format!("'sha256-{b64}'"));
        // The markup carries those bytes unchanged.
        let html = embedded_html("/p/1/v1/index.html", "T");
        assert!(html.ends_with(&format!("<script>{LISTENER_JS}</script>")));
        assert!(
            !LISTENER_JS.contains('<'),
            "nothing that could end the script"
        );
    }

    #[test]
    fn frame_attributes_are_escaped() {
        let html = embedded_html("/p/1/v1/a%20b.html", "A \"q\" <b> & 'x'");
        assert!(html.contains(r#"src="/p/1/v1/a%20b.html""#), "{html}");
        assert!(
            html.contains(r#"title="A &quot;q&quot; &lt;b&gt; &amp; &apos;x&apos;""#),
            "{html}"
        );
        assert!(html.contains(r#"sandbox="allow-scripts allow-popups allow-forms""#));
        assert!(!html.contains("allow-same-origin"));
    }

    #[test]
    fn csp_is_extended_in_place() {
        let base =
            "default-src 'self'; script-src 'none'; frame-src https://a.test; object-src 'none'";
        assert_eq!(
            extend_csp(base, "'self'", Some("'sha256-x'")),
            "default-src 'self'; script-src 'sha256-x'; frame-src https://a.test 'self'; object-src 'none'"
        );
        assert_eq!(
            extend_csp(base, "https://p.test", None),
            "default-src 'self'; script-src 'none'; frame-src https://a.test https://p.test; object-src 'none'"
        );
        assert_eq!(
            extend_csp("default-src 'none'", "'self'", Some("'sha256-x'")),
            "default-src 'none'; frame-src 'self'; script-src 'sha256-x'"
        );
    }

    #[test]
    fn the_fullscreen_page_escapes_and_has_no_script() {
        let page = fullscreen_page("vi", "<Blog>", "A & B", "https://p.test/1/v1/index.html");
        assert!(page.starts_with("<!doctype html>\n<html lang=\"vi\">"));
        assert!(page.contains("<title>A &amp; B</title>"));
        assert!(page.contains(">&lt;Blog&gt;</a>"));
        assert!(page.contains(r#"<iframe src="https://p.test/1/v1/index.html""#));
        assert!(!page.contains("<script"));
    }
}
