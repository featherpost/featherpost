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
//! - The portfolio: [`portfolio_page`], the same with its own bar, or none.

use std::sync::LazyLock;

use base64::Engine;
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::render::xml::{escape_attr, escape_text};
use fp_theme::SiteLanguage;

/// The parent-side listener, inserted verbatim between `<script>` and
/// `</script>` right after the frame's `<div>`. It finds its frame through
/// `document.currentScript`, accepts only messages whose source is that
/// frame's window and whose data is `{ featherpost: "height", value }` with
/// a finite number, and clamps the height to 300–20 000 px.
pub const LISTENER_JS: &str = r#"(function(){var s=document.currentScript,d=s&&s.previousElementSibling,f=d&&d.querySelector("iframe");if(!f)return;window.addEventListener("message",function(event){var m=event.data;if(event.source!==f.contentWindow||!m||m.featherpost!=="height"||typeof m.value!=="number"||!isFinite(m.value))return;f.style.height=Math.round(Math.min(20000,Math.max(300,m.value)))+"px";});})();"#;

static LISTENER_HASH: LazyLock<String> = LazyLock::new(|| script_hash(LISTENER_JS));

/// The CSP source that allows exactly the inline script `source`.
fn script_hash(source: &str) -> String {
    let digest = Sha256::digest(source.as_bytes());
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

/// The CSP source of [`LISTENER_JS`]: `'sha256-…'`, computed once.
pub fn listener_hash() -> &'static str {
    &LISTENER_HASH
}

/// What `frame-src` must allow for HTML posts: `https://{PAGES_HOST}` in
/// `split` mode, `'self'` (the `/p/` paths) otherwise.
pub fn frame_source(cfg: &Config) -> String {
    cfg.pages_origin().unwrap_or_else(|| "'self'".to_string())
}

/// The sandbox of every HTML post frame: scripts, popups and forms, but
/// never `allow-same-origin`.
const SANDBOX: &str = "allow-scripts allow-popups allow-forms";

/// What the portfolio's frame and files may do besides: a tab they open is
/// an ordinary one. Without it the sandbox follows into the new tab, and
/// sign-in and storage break on the sites a portfolio links to.
pub(crate) const PLAIN_POPUPS: &str = "allow-popups-to-escape-sandbox";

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

/// Extends a policy with a frame source and a script hash (from the theme
/// library, which the theme kit's dev server shares).
pub use fp_theme::csp::extend_csp;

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

/// What [`portfolio_page`] shows.
pub struct PortfolioPage<'a> {
    pub language: SiteLanguage,
    pub title: &'a str,
    pub description: &'a str,
    /// The page's absolute address.
    pub url: &'a str,
    /// What the frame loads.
    pub src: &'a str,
    /// `None`: nothing on the page names the blog.
    pub blog: Option<BlogLink<'a>>,
    /// `None` without a PDF.
    pub download: Option<Download<'a>>,
}

/// The blog, as the portfolio links to it.
pub struct BlogLink<'a> {
    pub name: &'a str,
    /// The blog's address.
    pub home: &'a str,
    /// The blog's icon: its address and content type.
    pub icon: Option<(&'a str, &'a str)>,
}

/// The download button.
pub struct Download<'a> {
    pub label: &'a str,
    /// `None` in a preview, where the button does nothing.
    pub url: Option<&'a str>,
}

/// The portfolio: the frame, under a bar with the link to the blog (or the
/// page's title) and the download button. With neither link nor PDF there is
/// no bar. Inline styles only, no script.
pub fn portfolio_page(page: &PortfolioPage<'_>) -> String {
    let title = escape_attr(page.title);
    let mut head = String::new();
    if !page.description.is_empty() {
        let description = escape_attr(page.description);
        head += &format!(
            "<meta name=\"description\" content=\"{description}\">\n\
             <meta property=\"og:description\" content=\"{description}\">\n"
        );
    }
    // An empty icon when the blog is not to be seen: without any, browsers
    // ask for `/favicon.ico`, which is the blog's.
    match page.blog.as_ref().map(|blog| (blog.name, blog.icon)) {
        Some((name, icon)) => {
            head += &format!(
                "<meta property=\"og:site_name\" content=\"{}\">\n",
                escape_attr(name)
            );
            if let Some((url, kind)) = icon {
                head += &format!(
                    "<link rel=\"icon\" type=\"{}\" href=\"{}\">\n",
                    escape_attr(kind),
                    escape_attr(url)
                );
            }
        }
        None => head += "<link rel=\"icon\" href=\"data:,\">\n",
    }
    format!(
        "<!doctype html>\n<html lang=\"{lang}\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{text}</title>\n<link rel=\"canonical\" href=\"{url}\">\n\
         <meta property=\"og:type\" content=\"website\">\n\
         <meta property=\"og:title\" content=\"{title}\">\n\
         <meta property=\"og:url\" content=\"{url}\">\n{head}\
         <style>{PORTFOLIO_STYLE}</style>\n</head>\n<body>\n{bar}\
         <iframe src=\"{src}\" sandbox=\"{SANDBOX} {PLAIN_POPUPS}\" referrerpolicy=\"no-referrer\" \
         title=\"{title}\"></iframe>\n</body>\n</html>\n",
        lang = escape_attr(page.language.code()),
        text = escape_text(page.title),
        url = escape_attr(page.url),
        bar = portfolio_bar(page),
        src = escape_attr(page.src),
    )
}

fn portfolio_bar(page: &PortfolioPage<'_>) -> String {
    if page.blog.is_none() && page.download.is_none() {
        return String::new();
    }
    let left = match &page.blog {
        Some(blog) => format!(
            "<a class=\"fp-name fp-home\" href=\"{}\"><span aria-hidden=\"true\">← </span>{}</a>",
            escape_attr(blog.home),
            escape_text(blog.name)
        ),
        None => format!("<span class=\"fp-name\">{}</span>", escape_text(page.title)),
    };
    let button = page.download.as_ref().map_or_else(String::new, |download| {
        let attributes = match download.url {
            Some(url) => format!("href=\"{}\"", escape_attr(url)),
            None => "aria-disabled=\"true\"".to_string(),
        };
        format!(
            "<a class=\"fp-get\" {attributes}>{DOWNLOAD_ICON}<span>{}</span></a>",
            escape_text(download.label)
        )
    });
    format!("<header class=\"fp-bar\">{left}{button}</header>\n")
}

const DOWNLOAD_ICON: &str = "<svg width=\"16\" height=\"16\" viewBox=\"0 0 24 24\" fill=\"none\" \
stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" \
aria-hidden=\"true\"><path d=\"M12 3v12M7 10l5 5 5-5M4 15v4a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-4\"/></svg>";

/// The name takes the room the button leaves and ends in an ellipsis. The
/// button is never cut: on a narrow screen a long text goes on two lines.
const PORTFOLIO_STYLE: &str = "html,body{margin:0;height:100%}\
body{display:flex;flex-direction:column;background:#fff;color:#15171c;\
font:15px/1.35 system-ui,-apple-system,\"Segoe UI\",sans-serif}\
.fp-bar{flex:none;min-height:56px;box-sizing:border-box;display:flex;align-items:center;gap:12px;\
padding:6px 20px;border-bottom:1px solid #e3e6ec}\
.fp-name{flex:1 1 0;min-width:88px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}\
.fp-home{color:inherit;font-weight:600;line-height:44px;text-decoration:none}\
.fp-home:hover,.fp-home:focus-visible{text-decoration:underline}\
.fp-get{flex:0 1 auto;min-width:0;display:inline-flex;align-items:center;gap:8px;min-height:44px;\
box-sizing:border-box;padding:4px 14px;border-radius:8px;background:#15171c;color:#fff;\
font-size:14px;font-weight:600;text-decoration:none;overflow-wrap:anywhere}\
.fp-get[href]:hover{background:#33363d}.fp-get svg{flex:none}\
.fp-get[aria-disabled]{opacity:.5;cursor:not-allowed}\
a:focus-visible{outline:2px solid currentColor;outline-offset:2px}\
iframe{flex:1 1 auto;width:100%;min-height:0;border:0;display:block}\
@media (max-width:480px){.fp-bar{padding:6px 12px}}\
@media (prefers-color-scheme:dark){body{background:#15171c;color:#f2f3f5}\
.fp-bar{border-color:#2c3038}.fp-get{background:#f2f3f5;color:#15171c}\
.fp-get[href]:hover{background:#d5d8dd}}";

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
    fn the_fullscreen_page_escapes_and_has_no_script() {
        let page = fullscreen_page("vi", "<Blog>", "A & B", "https://p.test/1/v1/index.html");
        assert!(page.starts_with("<!doctype html>\n<html lang=\"vi\">"));
        assert!(page.contains("<title>A &amp; B</title>"));
        assert!(page.contains(">&lt;Blog&gt;</a>"));
        assert!(page.contains(r#"<iframe src="https://p.test/1/v1/index.html""#));
        assert!(!page.contains("<script"));
        assert!(!page.contains(PLAIN_POPUPS));
    }

    fn portfolio(blog: bool, label: Option<&'static str>) -> String {
        portfolio_page(&PortfolioPage {
            language: SiteLanguage::Vi,
            title: "An <b> & \"co\"",
            description: "Kỹ sư \"backend\"",
            url: "https://b.test/portfolio",
            src: "/p/1/v1/index.html",
            blog: blog.then_some(BlogLink {
                name: "Ghi <chép>",
                home: "/",
                icon: Some(("/site-image/icon-1.png", "image/png")),
            }),
            download: label.map(|label| Download {
                label,
                url: Some("/portfolio/cv.pdf"),
            }),
        })
    }

    #[test]
    fn the_portfolio_bar_follows_the_blog_link_and_the_pdf() {
        let both = portfolio(true, Some("Tải CV (PDF)"));
        assert!(both.contains("← </span>Ghi &lt;chép&gt;</a>"), "{both}");
        assert!(both.contains("href=\"/portfolio/cv.pdf\""), "{both}");
        assert!(both.contains("<span>Tải CV (PDF)</span>"), "{both}");
        let pdf = portfolio(false, Some("Hồ sơ <1>"));
        assert!(
            pdf.contains("<span class=\"fp-name\">An &lt;b&gt; &amp;"),
            "{pdf}"
        );
        assert!(pdf.contains("<span>Hồ sơ &lt;1&gt;</span>"), "{pdf}");
        let link = portfolio(true, None);
        assert!(
            link.contains("fp-home") && !link.contains("<a class=\"fp-get\""),
            "{link}"
        );
        let none = portfolio(false, None);
        assert!(!none.contains("<header"), "{none}");
        for alone in [pdf, none] {
            for word in ["Ghi", "og:site_name", "/site-image/", "href=\"/\""] {
                assert!(!alone.contains(word), "{word}: {alone}");
            }
            assert!(alone.contains("<link rel=\"icon\" href=\"data:,\">"));
        }
        for page in [both, link] {
            assert!(page.contains("og:site_name") && page.contains("/site-image/icon-1.png"));
            assert!(page.contains("allow-popups-to-escape-sandbox"));
            assert!(!page.contains("<script") && !page.contains("allow-same-origin"));
            assert!(
                page.contains("content=\"An &lt;b&gt; &amp; &quot;co&quot;\""),
                "{page}"
            );
        }
    }

    #[test]
    fn a_long_name_is_cut_and_the_button_wraps() {
        for rule in [
            ".fp-name{flex:1 1 0;min-width:88px;overflow:hidden;text-overflow:ellipsis;",
            ".fp-get{flex:0 1 auto;min-width:0;",
        ] {
            assert!(PORTFOLIO_STYLE.contains(rule), "{rule}");
        }
        let button = PORTFOLIO_STYLE.split(".fp-get{").nth(1).unwrap();
        assert!(!button.split('}').next().unwrap().contains("nowrap"));
    }
}
