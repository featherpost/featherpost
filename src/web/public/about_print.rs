//! `GET /about/print`: the published About page on its own, for paper.
//!
//! A text page is built here, outside the theme, and opens the print dialog
//! with one fixed inline script. An HTML page is a redirect to its own
//! print version on the pages origin. While the page is a draft the address
//! answers like any unknown path.

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

use super::{finish, headers};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::fonts::{self, FontChoice};
use crate::render::xml::{escape_attr, escape_text};
use crate::services;
use crate::web::pages::{self, PRINT_JS};
use fp_theme::SiteLanguage;

/// The print version's address.
pub(super) const PATH: &str = "/about/print";

/// The exact start and end of an embedded video in a stored body.
const VIDEO_START: &str = "<div class=\"embed\"><iframe src=\"";
const VIDEO_END: &str = "</iframe></div>";

/// Ink on white whatever the reader's colour mode. On screen the sheet has
/// its margins as padding; on paper `@page` gives them.
const STYLE: &str = "@page{size:A4;margin:20mm}\
:root{color-scheme:light}\
body{max-width:170mm;margin:0 auto;padding:20mm 20px;background:#fff;color:#15171c;\
font:calc(16px * var(--font-scale,1))/1.5 var(--font-body,Literata,Georgia,\"Times New Roman\",serif);\
overflow-wrap:break-word}\
h1,h2,h3,h4{font-family:var(--font-heading,Literata,Georgia,\"Times New Roman\",serif);\
line-height:1.25;margin:1.2em 0 .4em;break-after:avoid}\
h1{font-size:2em;margin-top:0}h2{font-size:1.25em}h3,h4{font-size:1em}\
p,ul,ol,blockquote,pre,table,aside{margin:.5em 0}p{orphans:2;widows:2}\
ul,ol{padding-left:1.4em}li>p{margin:.2em 0}\
a{color:inherit;text-decoration:underline}\
img{max-width:100%;height:auto;break-inside:avoid}\
blockquote,.callout{margin-left:0;margin-right:0;padding-left:1em;border-left:2px solid #c4c8ce}\
pre,code{font-family:ui-monospace,Menlo,Consolas,monospace;font-size:.9em}\
pre{white-space:pre-wrap;padding:.6em .8em;border:1px solid #e3e5e8}pre code{font-size:1em}\
table{border-collapse:collapse;width:100%}th,td{border:1px solid #c4c8ce;padding:.3em .5em;\
text-align:left;vertical-align:top}th>p,td>p{margin:0}tr,.callout{break-inside:avoid}\
hr{border:0;border-top:1px solid #c4c8ce;margin:1.5em 0}\
.align-center{text-align:center}.align-right{text-align:right}.align-justify{text-align:justify}\
@media print{body{max-width:none;padding:0}}";

/// Outside the page cache: opened now and then, and cheap to build.
pub(super) fn routes() -> Router<AppState> {
    Router::new().route(PATH, get(show))
}

async fn show(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    let result = print_version(&state, &req_headers).await;
    finish(&state, &req_headers, PATH, result).await
}

async fn print_version(state: &AppState, req_headers: &HeaderMap) -> Result<Response, AppError> {
    let post = services::posts::published_about(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Some(view) = &post.html {
        // The address names the current version: a stored copy would miss
        // the next one.
        let mut res = Redirect::to(&pages::print_url(&state.cfg, view)).into_response();
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(res);
    }
    let site = services::settings::site(&state.db).await?;
    let fonts = services::fonts::choice(&state.db).await?;
    let body = services::media_html::enrich_body(&state.db, for_paper(&post.body_html)).await?;
    let html = page(site.language, &fonts, &post.title, &body);
    Ok(headers::page_with_csp(
        req_headers,
        html,
        headers::print_page_csp(),
    ))
}

/// The whole page. `body` is the post's sanitised HTML.
fn page(language: SiteLanguage, fonts: &FontChoice, title: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"{lang}\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"robots\" content=\"noindex\">\n<title>{title}</title>\n\
         {links}<style>{STYLE}</style>\n</head>\n<body>\n<h1>{title}</h1>\n{body}\n\
         <script {texts}>{PRINT_JS}</script>\n</body>\n</html>\n",
        lang = escape_attr(language.code()),
        title = escape_text(title),
        links = fonts::head_links(fonts, language),
        texts = pages::print_attributes(language),
    )
}

/// The stored body `html` for paper: videos are left out, and images load
/// at once, since the dialog may open before a reader scrolls to them. The
/// markup looked for holds quotes or angle brackets that the sanitiser
/// escapes in text and attributes, so only real tags match.
fn for_paper(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some((before, video)) = rest.split_once(VIDEO_START) {
        // Not the form the renderer writes: keep the text; the page's
        // policy loads no frame.
        let Some((_, after)) = video.split_once(VIDEO_END) else {
            break;
        };
        out.push_str(before);
        rest = after;
    }
    out.push_str(rest);
    out.replace(" loading=\"lazy\">", ">")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_cannot_end_its_element() {
        assert!(!PRINT_JS.contains('<'));
    }

    /// Lazy images of an uploaded page are loaded before the automatic
    /// print, waiting a few seconds at most, and the dialog opens once.
    #[test]
    fn images_load_before_the_automatic_print() {
        for part in [
            "image.loading = \"eager\";",
            "atMost(Promise.all([fonts, imagesLoaded()]), 4000)",
            "function openOnce() {",
            "try {\n          keepRoom();\n        } finally {\n          openOnce();\n        }",
        ] {
            assert!(PRINT_JS.contains(part), "{part}");
        }
    }

    /// The room for the bar also holds on a page that fixes the height of
    /// html or body (an element after the last line, a body that scrolls
    /// on its own kept above the bar, its padding and border counted, in
    /// pixels of the visible window), on screens only.
    #[test]
    fn the_room_for_the_bar_holds_on_screens_only() {
        for rule in [
            "var hidden = \"featherpost-room{display:none!important}\";",
            "room.textContent = hidden + \"@media screen{\" + rules + \"}\";",
            "\"featherpost-room{display:block!important;position:absolute!important;\"",
            "\"body{max-height:\" + Math.max(0, window.innerHeight - around) + \"px!important}\"",
            "px(\"paddingTop\") + px(\"paddingBottom\") +",
            "px(\"borderTopWidth\") + px(\"borderBottomWidth\");",
        ] {
            assert!(PRINT_JS.contains(rule), "{rule}");
        }
    }

    #[test]
    fn the_title_is_escaped() {
        let html = page(SiteLanguage::En, &FontChoice::default(), "<b> & \"c\"", "");
        assert_eq!(html.matches("&lt;b&gt; &amp;").count(), 2, "{html}");
        assert!(!html.contains("<b>"), "{html}");
    }

    #[test]
    fn videos_are_left_out_and_the_text_around_them_stays() {
        let video = format!("{VIDEO_START}https://v/1\" title=\"Video\">{VIDEO_END}");
        let html = format!("<p>a</p>{video}<p>b</p>{video}");
        assert_eq!(for_paper(&html), "<p>a</p><p>b</p>");
        for other in ["<p>a</p>", &format!("<p>b</p>{VIDEO_START}cut <p>c</p>")] {
            assert_eq!(for_paper(other), other);
        }
    }
}
