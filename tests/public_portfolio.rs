//! The public portfolio: `/portfolio`, its bar, its PDF, its two links with
//! the blog, and the preview of a draft.

mod common;

use std::collections::HashMap;

use axum::http::{Method, StatusCode};
use common::*;
use featherpost::repo;
use featherpost::security::preview::sign;
use featherpost::services::portfolio::{self, Links};
use featherpost::services::users::User;

const HOST: &str = "localhost";
const BLOG: &str = "blog.example.com";
const PDF: &[u8] = b"%PDF-1.4\nthe cv";
const MENU_ITEM: &str = r#"<a href="/portfolio">"#;

async fn admin(app: &TestApp) -> User {
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn put_pdf(app: &TestApp, name: &str) {
    let admin = admin(app).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upload");
    std::fs::write(&path, PDF).unwrap();
    portfolio::set_pdf(&app.state.portfolio_parts(), &admin, name, &path)
        .await
        .unwrap();
}

async fn vietnamese(app: &TestApp) {
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
    app.state.pages.clear();
}

/// A page that answers `200`.
async fn page(app: &TestApp, host: &str, path: &str) -> (HashMap<String, String>, String) {
    let (status, headers, body) = get(app, host, path).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    (headers, body)
}

/// The reply without what differs between any two requests.
fn comparable((status, mut headers, body): Reply) -> (StatusCode, Vec<(String, String)>, String) {
    headers.remove("x-request-id");
    let mut headers: Vec<_> = headers.into_iter().collect();
    headers.sort();
    (status, headers, body)
}

fn preview_path(app: &TestApp, id: i64) -> String {
    let expires_at = jiff::Timestamp::now().as_second() + 600;
    format!("/preview/{}", sign(&app.state.preview_key, id, expires_at))
}

async fn set_links(app: &TestApp, id: i64, to_blog: bool, in_menu: bool) {
    let admin = admin(app).await;
    let links = Links { to_blog, in_menu };
    portfolio::set_links(&app.state.portfolio_parts(), &admin, id, links)
        .await
        .unwrap();
}

/// No page, then a draft with a PDF: every address answers like an unknown
/// one, the PDF's address from before the move too.
#[tokio::test]
async fn a_draft_is_404_everywhere() {
    let app = app_with(&[]).await;
    let unknown = comparable(get(&app, HOST, "/nowhere").await);
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    let paths = ["/portfolio", "/portfolio/cv.pdf", "/about/cv.pdf"];
    for path in paths {
        assert_eq!(comparable(get(&app, HOST, path).await), unknown, "{path}");
    }
    portfolio_post(&app, false).await;
    put_pdf(&app, "cv.pdf").await;
    for path in paths {
        assert_eq!(comparable(get(&app, HOST, path).await), unknown, "{path}");
    }
    assert!(!page(&app, HOST, "/").await.1.contains("/portfolio"));
}

#[tokio::test]
async fn published_page_in_every_mode() {
    let single: &[(&str, &str)] = &[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)];
    for (app, host, origin, source) in [
        (app_with(&[]).await, HOST, "/p", "'self'"),
        (app_with(single).await, BLOG, "/p", "'self'"),
        (
            split_app().await,
            BLOG,
            "https://pages.example.com",
            "https://pages.example.com",
        ),
    ] {
        let id = portfolio_post(&app, true).await;
        let (headers, body) = page(&app, host, "/portfolio").await;
        let frame = format!(
            "<iframe src=\"{origin}/{id}/v1/index.html\" sandbox=\"allow-scripts allow-popups \
             allow-forms allow-popups-to-escape-sandbox\""
        );
        assert!(body.contains(&frame), "{body}");
        assert!(!body.contains("<script") && !body.contains("allow-same-origin"));
        assert!(body.contains(&format!("<title>{ABOUT_TITLE}</title>")));
        assert!(body.contains(r#"name="description" content="zebra summary""#));
        assert!(body.contains(r#"href="/"><span aria-hidden="true">← </span>"#));
        // No PDF, no button.
        assert!(!body.contains(r#"class="fp-get""#), "{body}");
        let csp = &headers["content-security-policy"];
        assert!(csp.contains("script-src 'none'"), "{csp}");
        assert!(csp.contains(source), "{csp}");
        assert_eq!(headers["cache-control"], "no-cache");
        assert!(headers.contains_key("etag"));
        // A cache hit sends the same policy.
        assert!(app.state.pages.bytes() > 0);
        let (hit, again) = page(&app, host, "/portfolio").await;
        assert_eq!(&hit["content-security-policy"], csp);
        assert_eq!(again, body);
    }
    let app = split_app().await;
    portfolio_post(&app, true).await;
    let (_, body) = page(&app, BLOG, "/portfolio").await;
    assert!(
        body.contains(r#"<link rel="canonical" href="https://blog.example.com/portfolio">"#),
        "{body}"
    );
}

/// The four states of the bar, on pages the cache already had.
#[tokio::test]
async fn the_bar_follows_the_link_and_the_pdf() {
    let app = app_with(&[]).await;
    sqlx::query(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('site_title', '\"Blogname\"')",
    )
    .execute(&app.db.write)
    .await
    .unwrap();
    let id = portfolio_post(&app, true).await;
    vietnamese(&app).await;
    let (_, body) = page(&app, HOST, "/portfolio").await;
    assert!(body.contains("Blogname</a>"), "{body}");

    put_pdf(&app, "cv.pdf").await;
    let (_, body) = page(&app, HOST, "/portfolio").await;
    assert!(body.contains(r#"class="fp-get" href="/portfolio/cv.pdf""#));
    assert!(body.contains("<span>Tải CV (PDF)</span>"), "{body}");
    let owner = admin(&app).await;
    let parts = app.state.portfolio_parts();
    portfolio::set_pdf_label(&parts, &owner, "Hồ sơ <năng lực>")
        .await
        .unwrap();
    let (_, body) = page(&app, HOST, "/portfolio").await;
    assert!(
        body.contains("<span>Hồ sơ &lt;năng lực&gt;</span>"),
        "{body}"
    );

    set_links(&app, id, false, true).await;
    let (_, body) = page(&app, HOST, "/portfolio").await;
    assert!(
        !body.contains("Blogname") && !body.contains("href=\"/\""),
        "{body}"
    );
    assert!(body.contains(&format!(r#"<span class="fp-name">{ABOUT_TITLE}</span>"#)));
    let shown = portfolio::overview(&parts, &owner)
        .await
        .unwrap()
        .pdf_shown();
    portfolio::remove_pdf(&parts, &owner, &shown).await.unwrap();
    let (_, body) = page(&app, HOST, "/portfolio").await;
    assert!(!body.contains("<header"), "{body}");
}

/// The menu item and the sitemap entry follow publishing and the switch;
/// the page itself needs only to be published.
#[tokio::test]
async fn menu_and_sitemap_follow_the_switch_and_publishing() {
    let app = split_app().await;
    let id = portfolio_post(&app, true).await;
    let owner = admin(&app).await;
    let listed = async || {
        let item = page(&app, BLOG, "/").await.1.contains(MENU_ITEM);
        let (_, map) = page(&app, BLOG, "/sitemap.xml").await;
        let entry = map.contains("<loc>https://blog.example.com/portfolio</loc>");
        assert_eq!(item, entry);
        item
    };
    assert!(listed().await);
    // Off, without touching the link on the page.
    set_links(&app, id, true, false).await;
    assert!(!listed().await);
    let (_, body) = page(&app, BLOG, "/portfolio").await;
    assert!(body.contains("fp-home\""), "{body}");
    set_links(&app, id, true, true).await;
    assert!(listed().await);
    featherpost::services::posts::unpublish(&app.db, &owner, id)
        .await
        .unwrap();
    app.state.pages.clear();
    assert!(!listed().await);
    assert_eq!(get(&app, BLOG, "/portfolio").await.0, StatusCode::NOT_FOUND);
}

/// Links to the PDF from before it moved still work.
#[tokio::test]
async fn the_former_pdf_address_redirects() {
    let app = app_with(&[]).await;
    portfolio_post(&app, true).await;
    assert_eq!(
        get(&app, HOST, "/about/cv.pdf").await.0,
        StatusCode::NOT_FOUND
    );
    put_pdf(&app, "cv.pdf").await;
    let (status, headers, _) = get(&app, HOST, "/about/cv.pdf").await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers["location"], "/portfolio/cv.pdf");
    assert_eq!(headers["cache-control"], "no-store");
}

/// The page belongs to no post list and has no address under `/posts/`.
#[tokio::test]
async fn the_page_is_in_no_list() {
    let app = app_with(&[]).await;
    portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    for path in ["/", "/posts", "/feed.xml", "/search?q=zebra"] {
        let (status, _, body) = get(&app, HOST, path).await;
        if status == StatusCode::OK {
            assert!(!body.contains("zebra summary"), "{path}: {body}");
        }
    }
    let headers: &[(&str, &[u8])] = &[("cookie", cookie.as_bytes())];
    let (_, _, body) = get_with(&app, HOST, "/admin/posts", headers).await;
    assert!(!body.contains(&format!(">{ABOUT_TITLE}<")), "{body}");
}

#[tokio::test]
async fn preview_shows_the_page() {
    let app = app_with(&[]).await;
    let id = portfolio_post(&app, false).await;
    put_pdf(&app, "cv.pdf").await;
    let (headers, body) = page(&app, HOST, &preview_path(&app, id)).await;
    assert!(body.contains("<iframe src=\"/p/t/"), "{body}");
    assert!(body.contains("allow-popups-to-escape-sandbox"), "{body}");
    assert!(
        body.contains(r#"class="fp-get" aria-disabled="true""#),
        "{body}"
    );
    assert!(!body.contains("/portfolio/cv.pdf"), "{body}");
    assert_eq!(headers["cache-control"], "no-store");
}

#[tokio::test]
async fn pdf_headers() {
    let app = split_app().await;
    portfolio_post(&app, true).await;
    put_pdf(&app, "cv.pdf").await;
    let (status, headers, bytes) = get_raw(&app, BLOG, "/portfolio/cv.pdf").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, PDF);
    assert_eq!(headers["content-type"], "application/pdf");
    assert_eq!(headers["content-length"], PDF.len().to_string());
    assert!(headers["content-disposition"].starts_with("attachment; "));
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    assert_eq!(headers["cache-control"], "no-cache");
    assert_eq!(app.state.pages.bytes(), 0, "never in the page cache");

    let tag = headers["etag"].clone();
    let fresh = [("if-none-match", tag.as_bytes())];
    let (status, again, body) = get_with(&app, BLOG, "/portfolio/cv.pdf", &fresh).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    for name in [
        "etag",
        "cache-control",
        "content-security-policy",
        "content-disposition",
        "x-content-type-options",
    ] {
        assert_eq!(again.get(name), headers.get(name), "{name}");
    }
    let old = [("if-none-match", b"\"0000\"".as_slice())];
    let (status, _, _) = get_with(&app, BLOG, "/portfolio/cv.pdf", &old).await;
    assert_eq!(status, StatusCode::OK);
    // No range support: the whole file, and the header says so.
    let range = [("range", b"bytes=0-3".as_slice())];
    let (status, ranged, body) = get_with(&app, BLOG, "/portfolio/cv.pdf", &range).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_bytes(), PDF);
    assert_eq!(ranged["accept-ranges"], "none");
    assert!(!ranged.contains_key("content-range"));
    let head = send(&app, Method::HEAD, BLOG, "/portfolio/cv.pdf", &[], "", None).await;
    assert_eq!(head.0, StatusCode::OK);
    assert!(head.2.is_empty());
}

#[tokio::test]
async fn without_a_stored_pdf_the_download_is_404() {
    let app = app_with(&[]).await;
    portfolio_post(&app, true).await;
    let unknown = comparable(get(&app, HOST, "/nowhere").await);
    let download = comparable(get(&app, HOST, "/portfolio/cv.pdf").await);
    assert_eq!(download, unknown);

    put_pdf(&app, "cv.pdf").await;
    let (_, path) = portfolio::published_pdf(&app.state.portfolio_parts())
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let download = comparable(get(&app, HOST, "/portfolio/cv.pdf").await);
    assert_eq!(download, unknown);
    // The page offers what works.
    let (_, body) = page(&app, HOST, "/portfolio").await;
    assert!(!body.contains(r#"class="fp-get""#), "{body}");
}

#[tokio::test]
async fn pdf_name_is_safe_in_the_header() {
    let app = app_with(&[]).await;
    portfolio_post(&app, true).await;
    let disposition = async |app: &TestApp| {
        let (status, headers, _) = get_raw(app, HOST, "/portfolio/cv.pdf").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key("x-evil"));
        headers["content-disposition"].clone()
    };
    for (name, expected) in [
        (
            "CV \"Huy\"\n.pdf",
            "attachment; filename=\"CV _Huy_.pdf\"; filename*=UTF-8''CV%20%22Huy%22.pdf",
        ),
        (
            "Hồ sơ.pdf",
            "attachment; filename=\"H_ s_.pdf\"; filename*=UTF-8''H%E1%BB%93%20s%C6%A1.pdf",
        ),
        (
            "../secret/CV.pdf",
            "attachment; filename=\"CV.pdf\"; filename*=UTF-8''CV.pdf",
        ),
    ] {
        put_pdf(&app, name).await;
        assert_eq!(disposition(&app).await, expected, "{name:?}");
    }
    // A name that did not go through the upload's cleaning (an old backup,
    // a hand-edited row) cannot break the header either.
    sqlx::query("UPDATE portfolio_page SET pdf_name = ?")
        .bind("a\r\nX-Evil: 1\\\";x.pdf")
        .execute(&app.db.write)
        .await
        .unwrap();
    let value = disposition(&app).await;
    assert_eq!(value.matches('"').count(), 2, "{value}");
    assert!(!value.contains(['\r', '\n', '\\']), "{value}");
}

const OWN: &str = "me.example.com";

async fn set_own_host(app: &TestApp) {
    let admin = admin(app).await;
    portfolio::set_host(&app.state.portfolio_parts(), &app.state.cfg, &admin, OWN)
        .await
        .unwrap();
}

/// On its own domain the page is `/`, the PDF `/cv.pdf`; the blog's old
/// addresses lead there, and nothing else of the blog answers there.
#[tokio::test]
async fn the_page_on_its_own_domain() {
    let single: &[(&str, &str)] = &[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)];
    for split in [true, false] {
        let app = if split {
            split_app().await
        } else {
            app_with(single).await
        };
        assert_eq!(get(&app, OWN, "/").await.0, StatusCode::MISDIRECTED_REQUEST);
        let id = portfolio_post(&app, true).await;
        put_pdf(&app, "cv.pdf").await;
        page(&app, BLOG, "/portfolio").await;
        set_own_host(&app).await;

        for host in [OWN, "ME.example.com:443"] {
            let (_, body) = page(&app, host, "/").await;
            assert!(
                body.contains(r#"rel="canonical" href="https://me.example.com/""#),
                "{body}"
            );
            assert!(
                body.contains(r#"href="https://blog.example.com/"><span"#),
                "{body}"
            );
            assert!(body.contains(r#"class="fp-get" href="/cv.pdf""#), "{body}");
            let src = if split {
                format!("https://pages.example.com/{id}/v1/index.html?on=me.example.com")
            } else {
                format!("/p/{id}/v1/index.html")
            };
            assert!(body.contains(&format!("<iframe src=\"{src}\"")), "{body}");
        }
        let (status, headers, bytes) = get_raw(&app, OWN, "/cv.pdf").await;
        assert_eq!((status, bytes.as_slice()), (StatusCode::OK, PDF));
        assert_eq!(headers["content-type"], "application/pdf");

        for (path, to) in [
            ("/portfolio", "https://me.example.com/"),
            ("/portfolio/cv.pdf", "https://me.example.com/cv.pdf"),
            ("/about/cv.pdf", "https://me.example.com/cv.pdf"),
        ] {
            let (status, headers, _) = get(&app, BLOG, path).await;
            assert_eq!(status, StatusCode::TEMPORARY_REDIRECT, "{path}");
            assert_eq!(headers["location"], to, "{path}");
            assert_eq!(headers["cache-control"], "no-store", "{path}");
        }
        let (_, home) = page(&app, BLOG, "/").await;
        assert!(
            home.contains(r#"<a href="https://me.example.com/">"#),
            "{home}"
        );
        let (_, map) = page(&app, BLOG, "/sitemap.xml").await;
        assert!(!map.contains("portfolio") && !map.contains(OWN), "{map}");

        for path in [
            "/admin",
            "/portfolio",
            "/about",
            "/posts",
            "/feed.xml",
            "/search?q=a",
            "/p/t/x/",
        ] {
            let (status, _, body) = get(&app, OWN, path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert!(!body.contains("<html"), "{path}: {body}");
        }
        // Unpublished: nothing at all.
        let owner = admin(&app).await;
        featherpost::services::posts::unpublish(&app.db, &owner, id)
            .await
            .unwrap();
        app.state.pages.clear();
        let unknown = comparable(get(&app, BLOG, "/nowhere").await);
        for path in ["/portfolio", "/portfolio/cv.pdf"] {
            assert_eq!(comparable(get(&app, BLOG, path).await), unknown, "{path}");
        }
        for path in ["/", "/cv.pdf"] {
            assert_eq!(
                get(&app, OWN, path).await.0,
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        assert_eq!(
            get(&app, "other.example.com", "/").await.0,
            StatusCode::MISDIRECTED_REQUEST
        );
    }
}

/// The page's files: framed by both domains in split mode; on the page's
/// own domain in single mode, without those of other posts.
#[tokio::test]
async fn the_files_on_its_own_domain() {
    let store = |app: &TestApp, id: i64| {
        let pages = app.state.cfg.pages_dir();
        let dir = featherpost::services::html_posts::version_dir(&pages, id, 1);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<p>x</p>").unwrap();
    };
    let app = split_app().await;
    let id = portfolio_post(&app, true).await;
    store(&app, id);
    set_own_host(&app).await;
    let path = format!("/{id}/v1/index.html?on=me.example.com");
    let (_, headers, _) = get(&app, "pages.example.com", &path).await;
    assert!(
        headers["content-security-policy"]
            .ends_with("frame-ancestors https://blog.example.com https://me.example.com"),
        "{headers:?}"
    );

    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)]).await;
    let id = portfolio_post(&app, true).await;
    store(&app, id);
    let other = about_post(&app, "html", true).await;
    store(&app, other);
    set_own_host(&app).await;
    let (status, headers, _) = get(&app, OWN, &format!("/p/{id}/v1/index.html")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-security-policy"].contains("frame-ancestors 'self'"));
    assert_eq!(
        get(&app, OWN, "/p/_featherpost/resize.js").await.0,
        StatusCode::OK
    );
    let path = format!("/p/{other}/v1/index.html");
    assert_eq!(get(&app, BLOG, &path).await.0, StatusCode::OK);
    assert_eq!(get(&app, OWN, &path).await.0, StatusCode::NOT_FOUND);
}

/// With the link to the blog off, the domain does not name the blog.
#[tokio::test]
async fn the_own_domain_can_leave_the_blog_out() {
    let app = split_app().await;
    let id = portfolio_post(&app, true).await;
    set_own_host(&app).await;
    set_links(&app, id, false, false).await;
    let (_, body) = page(&app, OWN, "/").await;
    assert!(!body.contains("blog.example.com"), "{body}");
}

/// Caddy asks before it gets a certificate.
#[tokio::test]
async fn certificates_only_for_served_names() {
    let app = split_app().await;
    let ask = async |domain: &str| {
        let path = format!("/tls-check?domain={domain}");
        get(&app, "featherpost:3000", &path).await.0
    };
    assert_eq!(ask(BLOG).await, StatusCode::OK);
    assert_eq!(ask(OWN).await, StatusCode::NOT_FOUND);
    set_own_host(&app).await;
    assert_eq!(ask(OWN).await, StatusCode::OK);
    for other in ["evil.example.com", ""] {
        assert_eq!(ask(other).await, StatusCode::NOT_FOUND, "{other}");
    }
}
