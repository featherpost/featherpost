//! The public portfolio, on the blog and on its own domain: its bar, its
//! PDF, its two links with the blog, the preview of a draft, and nothing in
//! split mode without a domain.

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
const OWN: &str = PORTFOLIO_HOST;
const MENU_ITEM: &str = r#"<a href="https://me.example.com/">"#;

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

/// Write the file of version 1 of HTML post `id`.
fn store_file(app: &TestApp, id: i64) {
    let pages = app.state.cfg.pages_dir();
    let dir = featherpost::services::html_posts::version_dir(&pages, id, 1);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<p>x</p>").unwrap();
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
/// one of its host.
#[tokio::test]
async fn a_draft_is_404_everywhere() {
    let app = portfolio_app().await;
    let unknown = comparable(get(&app, HOST, "/nowhere").await);
    let own_unknown = comparable(get(&app, OWN, "/nowhere").await);
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    assert_eq!(own_unknown.0, StatusCode::NOT_FOUND);
    for with_draft in [false, true] {
        if with_draft {
            portfolio_post(&app, false).await;
            put_pdf(&app, "cv.pdf").await;
        }
        for path in ["/portfolio", "/portfolio/cv.pdf", "/about/cv.pdf"] {
            assert_eq!(comparable(get(&app, HOST, path).await), unknown, "{path}");
        }
        for path in ["/", "/cv.pdf"] {
            assert_eq!(
                comparable(get(&app, OWN, path).await),
                own_unknown,
                "{path}"
            );
        }
    }
    assert!(!page(&app, HOST, "/").await.1.contains(OWN));
}

/// Split mode, published, but no domain (never set, or taken away): readers
/// find nothing of it, its files and its former PDF address included, and
/// the stored page is as it was.
#[tokio::test]
async fn split_without_a_domain_has_no_public_page() {
    let (host, files) = (BLOG, "pages.example.com");
    let app = split_app().await;
    let id = portfolio_post(&app, true).await;
    store_file(&app, id);
    put_pdf(&app, "cv.pdf").await;
    let unknown = comparable(get(&app, host, "/nowhere").await);
    for path in [
        "/portfolio",
        "/portfolio/cv.pdf",
        "/cv.pdf",
        "/about/cv.pdf",
    ] {
        assert_eq!(comparable(get(&app, host, path).await), unknown, "{path}");
    }
    let file = format!("/{id}/v1/index.html");
    assert_eq!(get(&app, files, &file).await.0, StatusCode::NOT_FOUND);
    let (_, home) = page(&app, host, "/").await;
    assert!(!home.contains(OWN) && !home.contains("ortfolio"), "{home}");
    let (_, map) = page(&app, host, "/sitemap.xml").await;
    assert!(!map.contains("portfolio"), "{map}");
    assert_eq!(get(&app, OWN, "/").await.0, StatusCode::MISDIRECTED_REQUEST);
    // The preview still works, its file too.
    let (_, body) = page(&app, host, &preview_path(&app, id)).await;
    let src = body.split("<iframe src=\"").nth(1).unwrap();
    let src = src.split('"').next().unwrap();
    let src = src.trim_start_matches("https://pages.example.com");
    assert_eq!(get(&app, files, src).await.0, StatusCode::OK, "{src}");
    assert!(repo::portfolio::is_published(&app.db.read).await.unwrap());
}

/// Single and local mode without a domain: the page and its PDF are the
/// blog's, with every part of it on that one host.
#[tokio::test]
async fn the_page_on_the_blog() {
    let single: &[(&str, &str)] = &[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)];
    // Local mode ignores the variable: every host is the blog there.
    let local: &[(&str, &str)] = &[("PORTFOLIO_HOST", OWN)];
    for (app, host, origin) in [
        (app_with(local).await, HOST, "http://localhost"),
        (app_with(single).await, BLOG, "https://blog.example.com"),
    ] {
        let id = portfolio_post(&app, false).await;
        store_file(&app, id);
        put_pdf(&app, "cv.pdf").await;
        let unknown = comparable(get(&app, host, "/nowhere").await);
        let addresses = ["/portfolio", "/portfolio/cv.pdf", "/about/cv.pdf"];
        for path in addresses {
            assert_eq!(comparable(get(&app, host, path).await), unknown, "{path}");
        }

        let owner = admin(&app).await;
        portfolio::publish(&app.state.cfg, &app.db, &owner, id)
            .await
            .unwrap();
        app.state.pages.clear();
        let (headers, body) = page(&app, host, "/portfolio").await;
        for part in [
            format!(r#"rel="canonical" href="{origin}/portfolio""#),
            format!(r#"href="{origin}/"><span"#),
            r#"class="fp-get" href="/portfolio/cv.pdf""#.to_string(),
            format!("<iframe src=\"/p/{id}/v1/index.html\""),
        ] {
            assert!(body.contains(&part), "{part}: {body}");
        }
        assert_eq!(headers["cache-control"], "no-cache");
        let tag = headers["etag"].clone();
        let fresh = [("if-none-match", tag.as_bytes())];
        let again = get_with(&app, host, "/portfolio", &fresh).await;
        assert_eq!(again.0, StatusCode::NOT_MODIFIED);
        let file = format!("/p/{id}/v1/index.html");
        let (status, headers, _) = get(&app, host, &file).await;
        assert_eq!(status, StatusCode::OK);
        let csp = &headers["content-security-policy"];
        assert!(csp.contains("allow-popups-to-escape-sandbox"), "{csp}");
        assert!(csp.contains("frame-ancestors 'self'"), "{csp}");

        let (status, headers, bytes) = get_raw(&app, host, "/portfolio/cv.pdf").await;
        assert_eq!((status, bytes.as_slice()), (StatusCode::OK, PDF));
        assert_eq!(
            headers["content-security-policy"],
            "default-src 'none'; sandbox"
        );
        assert!(headers["content-disposition"].starts_with("attachment; "));
        let (status, headers, _) = get(&app, host, "/about/cv.pdf").await;
        assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(headers["location"], "/portfolio/cv.pdf");

        // The menu and the sitemap have it while the switch is on.
        let listed = async || {
            let (_, home) = page(&app, host, "/").await;
            let (_, map) = page(&app, host, "/sitemap.xml").await;
            (
                home.contains(r#"<a href="/portfolio">"#),
                map.contains(&format!("<loc>{origin}/portfolio</loc>")),
            )
        };
        assert_eq!(listed().await, (true, true));
        set_links(&app, id, true, false).await;
        assert_eq!(listed().await, (false, false));
        page(&app, host, "/portfolio").await;
        // The link to the blog can be off here too.
        set_links(&app, id, false, true).await;
        let (_, body) = page(&app, host, "/portfolio").await;
        assert!(!body.contains("fp-home\""), "{body}");

        featherpost::services::posts::unpublish(&app.db, &owner, id)
            .await
            .unwrap();
        app.state.pages.clear();
        for path in addresses {
            assert_eq!(comparable(get(&app, host, path).await), unknown, "{path}");
        }
        assert_eq!(listed().await, (false, false));
    }
}

#[tokio::test]
async fn published_page_in_every_mode() {
    for (app, origin, source) in [
        (portfolio_app().await, "/p", "'self'"),
        (
            split_portfolio_app().await,
            "https://pages.example.com",
            "https://pages.example.com",
        ),
    ] {
        let id = portfolio_post(&app, true).await;
        let (headers, body) = page(&app, OWN, "/").await;
        assert!(
            body.contains(&format!("<iframe src=\"{origin}/{id}/v1/index.html")),
            "{body}"
        );
        assert!(body.contains(
            "sandbox=\"allow-scripts allow-popups allow-forms allow-popups-to-escape-sandbox\""
        ));
        assert!(!body.contains("<script") && !body.contains("allow-same-origin"));
        assert!(body.contains(&format!("<title>{ABOUT_TITLE}</title>")));
        assert!(body.contains(r#"name="description" content="zebra summary""#));
        assert!(body.contains(r#"/"><span aria-hidden="true">← </span>"#));
        // No PDF, no button.
        assert!(!body.contains(r#"class="fp-get""#), "{body}");
        let csp = &headers["content-security-policy"];
        assert!(csp.contains("script-src 'none'"), "{csp}");
        assert!(csp.contains(source), "{csp}");
        assert_eq!(headers["cache-control"], "no-cache");
        assert!(headers.contains_key("etag"));
    }
}

/// The four states of the bar, on pages the cache already had.
#[tokio::test]
async fn the_bar_follows_the_link_and_the_pdf() {
    let app = portfolio_app().await;
    sqlx::query(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('site_title', '\"Blogname\"')",
    )
    .execute(&app.db.write)
    .await
    .unwrap();
    let id = portfolio_post(&app, true).await;
    vietnamese(&app).await;
    let (_, body) = page(&app, OWN, "/").await;
    assert!(body.contains("Blogname</a>"), "{body}");

    put_pdf(&app, "cv.pdf").await;
    let (_, body) = page(&app, OWN, "/").await;
    assert!(body.contains(r#"class="fp-get" href="/cv.pdf""#));
    assert!(body.contains("<span>Tải CV (PDF)</span>"), "{body}");
    let owner = admin(&app).await;
    let parts = app.state.portfolio_parts();
    portfolio::set_pdf_label(&parts, &owner, "Hồ sơ <năng lực>")
        .await
        .unwrap();
    let (_, body) = page(&app, OWN, "/").await;
    assert!(
        body.contains("<span>Hồ sơ &lt;năng lực&gt;</span>"),
        "{body}"
    );

    set_links(&app, id, false, true).await;
    let (_, body) = page(&app, OWN, "/").await;
    assert!(
        !body.contains("Blogname") && !body.contains("localhost"),
        "{body}"
    );
    assert!(body.contains(&format!(r#"<span class="fp-name">{ABOUT_TITLE}</span>"#)));
    let shown = portfolio::overview(&parts, &owner)
        .await
        .unwrap()
        .pdf_shown();
    portfolio::remove_pdf(&parts, &owner, &shown).await.unwrap();
    let (_, body) = page(&app, OWN, "/").await;
    assert!(!body.contains("<header"), "{body}");
}

/// The menu item follows publishing and the switch; the page itself needs
/// only to be published. The blog's sitemap never lists another domain.
#[tokio::test]
async fn the_menu_follows_the_switch_and_publishing() {
    let app = split_portfolio_app().await;
    let id = portfolio_post(&app, true).await;
    let owner = admin(&app).await;
    let listed = async || {
        let (_, map) = page(&app, BLOG, "/sitemap.xml").await;
        assert!(!map.contains("portfolio") && !map.contains(OWN), "{map}");
        page(&app, BLOG, "/").await.1.contains(MENU_ITEM)
    };
    assert!(listed().await);
    // Off, without touching the link on the page.
    set_links(&app, id, true, false).await;
    assert!(!listed().await);
    let (_, body) = page(&app, OWN, "/").await;
    assert!(body.contains("fp-home\""), "{body}");
    set_links(&app, id, true, true).await;
    assert!(listed().await);
    featherpost::services::posts::unpublish(&app.db, &owner, id)
        .await
        .unwrap();
    app.state.pages.clear();
    assert!(!listed().await);
    assert_eq!(get(&app, OWN, "/").await.0, StatusCode::NOT_FOUND);
}

/// Links to the PDF from before it moved still work.
#[tokio::test]
async fn the_former_pdf_address_redirects() {
    let app = portfolio_app().await;
    portfolio_post(&app, true).await;
    assert_eq!(
        get(&app, HOST, "/about/cv.pdf").await.0,
        StatusCode::NOT_FOUND
    );
    put_pdf(&app, "cv.pdf").await;
    let (status, headers, _) = get(&app, HOST, "/about/cv.pdf").await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers["location"], "https://me.example.com/cv.pdf");
    assert_eq!(headers["cache-control"], "no-store");
}

/// The page belongs to no post list and has no address under `/posts/`.
#[tokio::test]
async fn the_page_is_in_no_list() {
    let app = portfolio_app().await;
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
    let app = portfolio_app().await;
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
    let app = split_portfolio_app().await;
    portfolio_post(&app, true).await;
    put_pdf(&app, "cv.pdf").await;
    let (status, headers, bytes) = get_raw(&app, OWN, "/cv.pdf").await;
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
    let (status, again, body) = get_with(&app, OWN, "/cv.pdf", &fresh).await;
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
    let (status, _, _) = get_with(&app, OWN, "/cv.pdf", &old).await;
    assert_eq!(status, StatusCode::OK);
    // No range support: the whole file, and the header says so.
    let range = [("range", b"bytes=0-3".as_slice())];
    let (status, ranged, body) = get_with(&app, OWN, "/cv.pdf", &range).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_bytes(), PDF);
    assert_eq!(ranged["accept-ranges"], "none");
    assert!(!ranged.contains_key("content-range"));
    let head = send(&app, Method::HEAD, OWN, "/cv.pdf", &[], "", None).await;
    assert_eq!(head.0, StatusCode::OK);
    assert!(head.2.is_empty());
}

#[tokio::test]
async fn without_a_stored_pdf_the_download_is_404() {
    let app = portfolio_app().await;
    portfolio_post(&app, true).await;
    let unknown = comparable(get(&app, OWN, "/nowhere").await);
    let download = comparable(get(&app, OWN, "/cv.pdf").await);
    assert_eq!(download, unknown);

    put_pdf(&app, "cv.pdf").await;
    let (_, path) = portfolio::published_pdf(&app.state.portfolio_parts())
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let download = comparable(get(&app, OWN, "/cv.pdf").await);
    assert_eq!(download, unknown);
    // The page offers what works.
    let (_, body) = page(&app, OWN, "/").await;
    assert!(!body.contains(r#"class="fp-get""#), "{body}");
}

#[tokio::test]
async fn pdf_name_is_safe_in_the_header() {
    let app = portfolio_app().await;
    portfolio_post(&app, true).await;
    let disposition = async |app: &TestApp| {
        let (status, headers, _) = get_raw(app, OWN, "/cv.pdf").await;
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

/// The page is `/`, the PDF `/cv.pdf`; nothing else of the blog answers
/// there, and the blog answers for neither.
#[tokio::test]
async fn the_page_on_its_own_domain() {
    let single: &[(&str, &str)] = &[
        ("DEPLOY_MODE", "single"),
        ("PUBLIC_HOST", BLOG),
        ("PORTFOLIO_HOST", OWN),
    ];
    for split in [true, false] {
        let app = if split {
            split_portfolio_app().await
        } else {
            app_with(single).await
        };
        let id = portfolio_post(&app, true).await;
        put_pdf(&app, "cv.pdf").await;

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

        let unknown = comparable(get(&app, BLOG, "/nowhere").await);
        // In single mode the addresses on the blog lead to the domain.
        for (path, to) in [
            ("/portfolio", "https://me.example.com/"),
            ("/portfolio/cv.pdf", "https://me.example.com/cv.pdf"),
        ] {
            let reply = get(&app, BLOG, path).await;
            if split {
                assert_eq!(comparable(reply), unknown, "{path}");
            } else {
                assert_eq!(reply.0, StatusCode::TEMPORARY_REDIRECT, "{path}");
                assert_eq!(reply.1["location"], to);
                assert_eq!(reply.1["cache-control"], "no-store");
            }
        }
        let (_, home) = page(&app, BLOG, "/").await;
        assert!(
            home.contains(r#"<a href="https://me.example.com/">"#),
            "{home}"
        );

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
    let app = split_portfolio_app().await;
    let id = portfolio_post(&app, true).await;
    store_file(&app, id);
    let path = format!("/{id}/v1/index.html?on=me.example.com");
    let (_, headers, _) = get(&app, "pages.example.com", &path).await;
    assert!(
        headers["content-security-policy"].ends_with("; frame-ancestors https://me.example.com"),
        "{headers:?}"
    );

    let app = portfolio_app().await;
    let id = portfolio_post(&app, true).await;
    store_file(&app, id);
    let other = about_post(&app, "html", true).await;
    store_file(&app, other);
    let (status, headers, _) = get(&app, OWN, &format!("/p/{id}/v1/index.html")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-security-policy"].contains("frame-ancestors 'self'"));
    // Not on the blog's host too.
    let path = format!("/p/{id}/v1/index.html");
    assert_eq!(get(&app, HOST, &path).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        get(&app, OWN, "/p/_featherpost/resize.js").await.0,
        StatusCode::OK
    );
    let path = format!("/p/{other}/v1/index.html");
    assert_eq!(get(&app, HOST, &path).await.0, StatusCode::OK);
    let (status, headers, _) = get(&app, OWN, &path).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(headers["content-security-policy"].starts_with("sandbox"));
}

/// With the link to the blog off, the domain does not name the blog.
#[tokio::test]
async fn the_own_domain_can_leave_the_blog_out() {
    let app = split_portfolio_app().await;
    let id = portfolio_post(&app, true).await;
    set_links(&app, id, false, false).await;
    let (_, body) = page(&app, OWN, "/").await;
    assert!(!body.contains("blog.example.com"), "{body}");
}
