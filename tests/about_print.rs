//! The print version of the About page: the page built from its text, the
//! redirect to an uploaded HTML page, and the one response of the pages
//! origin that may open dialogs.

mod common;

use std::collections::{BTreeMap, HashMap};

use axum::http::{Method, StatusCode};
use base64::Engine;
use common::*;
use featherpost::config::DeployMode;
use featherpost::repo;
use featherpost::security::preview::sign_theme;
use featherpost::services::{html_posts, posts};
use featherpost::web::pages;
use sha2::{Digest, Sha256};

const HOST: &str = "localhost";
const BLOG: &str = "blog.example.com";
const PAGES: &str = "pages.example.com";
const PRINT: &str = "/about/print";
const HINT_EN: &str =
    "If the print dialog does not open, open this page in Chrome or Safari and choose Print.";
const HINT_VI: &str =
    "Nếu hộp thoại in không hiện, hãy mở trang này bằng Chrome hoặc Safari rồi chọn In.";

const ENTRY: &str = "<!doctype html><title>CV</title><body><p>An</p></body></html>";
const OTHER: &str = "<!doctype html><body><p>More</p></body></html>";

/// A blog in one deploy mode: the hosts of its public and pages routes, the
/// path of the pages routes and the policy of everything below it.
struct Blog {
    app: TestApp,
    public: &'static str,
    pages: &'static str,
    base: &'static str,
    csp: &'static str,
}

async fn blogs() -> [Blog; 3] {
    let own_host = "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'self'";
    let single: &[(&str, &str)] = &[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)];
    let blog = |app, public, pages, base, csp| Blog {
        app,
        public,
        pages,
        base,
        csp,
    };
    [
        blog(app_with(&[]).await, HOST, HOST, "/p", own_host),
        blog(app_with(single).await, BLOG, BLOG, "/p", own_host),
        blog(
            split_app().await,
            BLOG,
            PAGES,
            "",
            "sandbox allow-scripts allow-popups allow-forms; \
             frame-ancestors https://blog.example.com",
        ),
    ]
}

impl Blog {
    /// The reply of the pages routes to `path`.
    async fn page(&self, path: &str) -> Reply {
        get(&self.app, self.pages, &format!("{}{path}", self.base)).await
    }
}

/// Write the files of version 1 of HTML post `id`.
fn store_files(app: &TestApp, id: i64) {
    let dir = html_posts::version_dir(&app.state.cfg.pages_dir(), id, 1);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), ENTRY).unwrap();
    std::fs::write(dir.join("other.html"), OTHER).unwrap();
    std::fs::write(dir.join("style.css"), "p{}").unwrap();
}

/// The About page as an uploaded HTML page, with its files.
async fn html_about(app: &TestApp, published: bool) -> i64 {
    let id = about_post(app, "html", published).await;
    store_files(app, id);
    id
}

/// A published HTML post that is not the About page, with the same files.
async fn html_post(app: &TestApp) -> i64 {
    let id = about_post(app, "html", true).await;
    sqlx::query("UPDATE posts SET placement = 'post', slug = 'demo' WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    store_files(app, id);
    id
}

/// The headers without the one that differs between any two requests.
fn stable(mut headers: HashMap<String, String>) -> BTreeMap<String, String> {
    headers.remove("x-request-id");
    headers.into_iter().collect()
}

fn header_set(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

async fn vietnamese(app: &TestApp) {
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
}

/// Give the About page the rich text `content`, as the editor would.
async fn write_about(app: &TestApp, id: i64, content: serde_json::Value) {
    let author = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let content = serde_json::json!({ "type": "doc", "content": content }).to_string();
    let draft = posts::Draft {
        title: ABOUT_TITLE,
        summary: "",
        slug: None,
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    let other = posts::create_with(&app.db, &author, &draft).await.unwrap();
    sqlx::query(
        "UPDATE post_revisions SET body_html = (SELECT r.body_html FROM post_revisions r \
         JOIN posts p ON p.current_revision_id = r.id WHERE p.id = ?) \
         WHERE id = (SELECT current_revision_id FROM posts WHERE id = ?)",
    )
    .bind(other)
    .bind(id)
    .execute(&app.db.write)
    .await
    .unwrap();
}

/// The content of the page's one script.
fn only_script(html: &str) -> &str {
    assert_eq!(html.matches("<script").count(), 1, "{html}");
    let tag = html.find("<script").unwrap();
    let start = tag + html[tag..].find('>').unwrap() + 1;
    let end = start + html[start..].find("</script>").unwrap();
    &html[start..end]
}

#[tokio::test]
async fn draft_print_is_404() {
    for kind in ["text", "html"] {
        let app = app_with(&[]).await;
        let reply = |reply: Reply| (reply.0, stable(reply.1), reply.2);
        let unknown = reply(get(&app, HOST, "/nowhere").await);
        assert_eq!(unknown.0, StatusCode::NOT_FOUND);
        assert_eq!(reply(get(&app, HOST, PRINT).await), unknown, "no page");
        about_post(&app, kind, false).await;
        assert_eq!(reply(get(&app, HOST, PRINT).await), unknown, "{kind} draft");
    }
}

#[tokio::test]
async fn markdown_print_page() {
    for blog in blogs().await {
        about_post(&blog.app, "text", true).await;
        let (status, headers, body) = get(&blog.app, blog.public, PRINT).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains(&format!("<h1>{ABOUT_TITLE}</h1>")), "{body}");
        assert!(body.contains("<p>zebra</p>"), "{body}");
        assert!(body.contains("<html lang=\"en\">"), "{body}");
        assert!(body.contains("@page{size:A4;margin:"), "{body}");
        assert!(body.contains("/fonts/fonts.css?v="), "the blog's fonts");
        for absent in ["<iframe", "<nav", "<header", "/assets/", "/about\""] {
            assert!(!body.contains(absent), "{absent}: {body}");
        }

        // One fixed script, allowed by its hash and nothing else.
        let script = only_script(&body);
        assert!(script.contains("window.print()"), "{script}");
        assert!(script.contains("@media print{:host{display:none!important}}"));
        let digest =
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(script.as_bytes()));
        let csp = &headers["content-security-policy"];
        let sources: Vec<&str> = csp
            .split("; ")
            .filter(|directive| directive.starts_with("script-src"))
            .collect();
        assert_eq!(sources, [format!("script-src 'sha256-{digest}'")], "{csp}");
        assert!(csp.starts_with("default-src 'none'; "), "{csp}");
        assert!(csp.contains("img-src 'self' https: http: data:;"), "{csp}");
        assert!(!csp.contains("frame-src"), "{csp}");
        assert!(body.contains(&format!("data-hint=\"{HINT_EN}\"")), "{body}");

        // Revalidated with its own policy, and never in the page cache.
        assert_eq!(headers["cache-control"], "no-cache");
        let fresh = [("if-none-match", headers["etag"].as_bytes())];
        let (status, again, _) = get_with(&blog.app, blog.public, PRINT, &fresh).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert_eq!(&again["content-security-policy"], csp);
        assert_eq!(blog.app.state.pages.bytes(), 0);

        // A PDF changes the button, not this page.
        sqlx::query(
            "UPDATE about_page SET pdf_sha256 = 'a', pdf_name = 'cv.pdf', pdf_size = 1, \
             pdf_uploaded_at = '2026-12-01T05:00:00.000Z', \
             pdf_checked_at = '2026-12-01T05:00:00.000Z'",
        )
        .execute(&blog.app.db.write)
        .await
        .unwrap();
        assert_eq!(get(&blog.app, blog.public, PRINT).await.2, body);

        vietnamese(&blog.app).await;
        let body = get(&blog.app, blog.public, PRINT).await.2;
        assert!(body.contains("<html lang=\"vi\">"), "{body}");
        assert!(
            body.contains(&format!("data-print=\"In\" data-hint=\"{HINT_VI}\"")),
            "{body}"
        );
    }
}

#[tokio::test]
async fn print_page_keeps_images_and_links_and_leaves_videos_out() {
    let app = app_with(&[]).await;
    let id = about_post(&app, "text", true).await;
    let code = "<img loading=\"lazy\"> <div class=\"embed\"><iframe src=\"x\"></iframe></div>";
    write_about(
        &app,
        id,
        serde_json::json!([
            { "type": "image", "attrs": { "src": "https://img.example/a.png", "alt": code } },
            { "type": "embed", "attrs": { "provider": "youtube", "id": "dQw4w9WgXcQ" } },
            { "type": "embed", "attrs": { "provider": "vimeo", "id": "76979871" } },
            { "type": "paragraph", "content": [
                { "type": "text", "text": "GitHub", "marks": [
                    { "type": "link", "attrs": { "href": "https://github.com/example" } }
                ] },
                { "type": "text", "text": code }
            ] }
        ]),
    )
    .await;
    let (status, _, body) = get(&app, HOST, PRINT).await;
    assert_eq!(status, StatusCode::OK);
    for video in ["<iframe", "class=\"embed\"><iframe", "youtube", "vimeo"] {
        assert!(!body.contains(video), "{video}: {body}");
    }
    // Off-screen images must be there before the dialog opens.
    let image = body.find("<img src=\"https://img.example/a.png\"").unwrap();
    let tag = &body[image..image + body[image..].find("\">").unwrap() + 2];
    assert!(!tag.contains(" loading=\"lazy\""), "{tag}");
    assert!(body.contains("<a href=\"https://github.com/example\""));
    // Markup shown as text stays as it is.
    assert!(
        body.contains("&lt;img loading=\"lazy\"&gt; &lt;div class=\"embed\"&gt;"),
        "{body}"
    );
}

/// The paper shows no preview banner: the page is not the theme's.
#[tokio::test]
async fn a_theme_preview_does_not_change_the_print_page() {
    let app = app_with(&[]).await;
    about_post(&app, "text", true).await;
    let expires_at = jiff::Timestamp::now().as_second() + 600;
    let token = sign_theme(&app.state.preview_key, "default", expires_at);
    let cookie = format!("fp_theme_preview={token}");
    let extra = [("cookie", cookie.as_bytes())];
    let themed = get_with(&app, HOST, "/about", &extra).await.2;
    assert!(themed.contains("Previewing theme"), "{themed}");
    let body = get_with(&app, HOST, PRINT, &extra).await.2;
    assert_eq!(body, get(&app, HOST, PRINT).await.2);
}

#[tokio::test]
async fn html_print_redirects() {
    for blog in blogs().await {
        let id = html_about(&blog.app, true).await;
        let (status, headers, _) = get(&blog.app, blog.public, PRINT).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let origin = match blog.app.mode {
            DeployMode::Split => "https://pages.example.com",
            DeployMode::Single | DeployMode::Local => "/p",
        };
        let location = &headers["location"];
        assert_eq!(location, &format!("{origin}/{id}/v1/index.html?print=1"));
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(blog.app.state.pages.bytes(), 0);

        let path = location.strip_prefix(origin).unwrap();
        let reply = blog.page(path).await;
        assert_eq!(reply.0, StatusCode::OK);
        assert!(reply.2.contains("print.js"), "{}", reply.2);
    }
}

#[tokio::test]
async fn only_the_about_entry_may_open_dialogs() {
    for blog in blogs().await {
        let base = blog.base;
        let resize = format!("<script src=\"{base}/_featherpost/resize.js\"></script>");
        let print = format!(
            "<script src=\"{base}/_featherpost/print.js\" data-print=\"Print\" \
             data-hint=\"{HINT_EN}\"></script>"
        );
        let about = html_about(&blog.app, true).await;
        let path = format!("/{about}/v1/index.html");

        let (status, headers, body) = blog.page(&format!("{path}?print=1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            ENTRY.replace("</body>", &format!("{resize}{print}</body>"))
        );
        // The policy of the other pages with this one word added, and no
        // copy a cache could hand out for another address.
        let widened = blog
            .csp
            .replace("allow-forms;", "allow-forms allow-modals;");
        let expected = header_set(&[
            ("accept-ranges", "none"),
            ("cache-control", "no-store"),
            ("content-length", &body.len().to_string()),
            ("content-security-policy", &widened),
            ("content-type", "text/html; charset=utf-8"),
            ("referrer-policy", "no-referrer"),
            ("access-control-allow-origin", "*"),
            ("x-content-type-options", "nosniff"),
        ]);
        assert_eq!(stable(headers), expected);

        // The entry file by its other address is the same page.
        let (_, headers, _) = blog.page(&format!("/{about}/v1/?print=1")).await;
        assert_eq!(headers["content-security-policy"], widened);

        // Nothing but exactly `print=1`.
        let plain = ENTRY.replace("</body>", &format!("{resize}</body>"));
        for query in [
            "",
            "?",
            "?print",
            "?print=",
            "?print=0",
            "?print=01",
            "?print=%31",
            "?PRINT=1",
            "?print=1&print=1",
            "?print=1&x=1",
            "?x=1&print=1",
        ] {
            let (status, headers, body) = blog.page(&format!("{path}{query}")).await;
            assert_eq!(status, StatusCode::OK, "{query}");
            assert_eq!(headers["content-security-policy"], blog.csp, "{query}");
            assert_eq!(body, plain, "{query}");
        }

        let script = blog.page("/_featherpost/print.js").await;
        assert_eq!(script.0, StatusCode::OK);
        let expected = header_set(&[
            ("cache-control", "public, max-age=86400"),
            ("content-length", &script.2.len().to_string()),
            ("content-security-policy", blog.csp),
            ("content-type", "text/javascript"),
            ("referrer-policy", "no-referrer"),
            ("access-control-allow-origin", "*"),
            ("x-content-type-options", "nosniff"),
        ]);
        assert_eq!(stable(script.1), expected);
    }
}

#[tokio::test]
async fn a_hidden_about_page_never_opens_dialogs() {
    for change in [
        "UPDATE posts SET status = 'draft'",
        "UPDATE posts SET deleted_at = '2026-02-02T00:00:00.000Z'",
        "UPDATE posts SET current_html_version_id = NULL",
    ] {
        for blog in blogs().await {
            let id = html_about(&blog.app, true).await;
            sqlx::query(change)
                .execute(&blog.app.db.write)
                .await
                .unwrap();
            let reply = blog.page(&format!("/{id}/v1/index.html?print=1")).await;
            assert_eq!(reply.0, StatusCode::NOT_FOUND, "{change}");
            assert_eq!(reply.1["content-security-policy"], blog.csp, "{change}");
            assert!(!reply.2.contains("print.js"), "{change}");
        }
    }
    // A page that was replaced is an ordinary hidden post.
    for blog in blogs().await {
        let id = html_about(&blog.app, true).await;
        sqlx::query("UPDATE posts SET placement = 'about_old'")
            .execute(&blog.app.db.write)
            .await
            .unwrap();
        let reply = blog.page(&format!("/{id}/v1/index.html?print=1")).await;
        assert_eq!(reply.1["content-security-policy"], blog.csp);
        assert!(!reply.2.contains("print.js"));
    }
}

/// The wider policy goes with the page only, never with an error.
#[tokio::test]
async fn a_missing_entry_file_is_404_with_the_normal_policy() {
    for blog in blogs().await {
        let id = html_about(&blog.app, true).await;
        let dir = html_posts::version_dir(&blog.app.state.cfg.pages_dir(), id, 1);
        std::fs::remove_file(dir.join("index.html")).unwrap();
        let reply = blog.page(&format!("/{id}/v1/index.html?print=1")).await;
        assert_eq!(reply.0, StatusCode::NOT_FOUND);
        assert_eq!(reply.1["content-security-policy"], blog.csp);
        assert_eq!(reply.1["cache-control"], "no-store");
    }
}

/// The whole header set of every other response of the pages origin, with
/// and without `?print=1`, as it was before the print version existed.
#[tokio::test]
async fn every_other_pages_response_keeps_its_headers() {
    for blog in blogs().await {
        let isolated = |pairs: &[(&str, &str)]| {
            let mut set = header_set(pairs);
            set.extend(header_set(&[
                ("content-security-policy", blog.csp),
                ("referrer-policy", "no-referrer"),
                ("access-control-allow-origin", "*"),
                ("x-content-type-options", "nosniff"),
            ]));
            set
        };
        let file = |content_type: &str, cache_control: &str, len: usize| {
            isolated(&[
                ("accept-ranges", "none"),
                ("cache-control", cache_control),
                ("content-length", &len.to_string()),
                ("content-type", content_type),
            ])
        };
        let tag = format!(
            "<script src=\"{}/_featherpost/resize.js\"></script>",
            blog.base
        );
        let (html, css) = ("text/html; charset=utf-8", "text/css; charset=utf-8");
        let published = "public, max-age=300";
        let post = html_post(&blog.app).await;
        let about = html_about(&blog.app, true).await;

        let preview = |id: i64, file: &str| {
            let url = pages::preview_page_url(&blog.app.state, id, 1, file);
            url[url.find("/t/").unwrap()..].to_string()
        };
        for (path, expected) in [
            (
                format!("/{post}/v1/index.html"),
                file(html, published, ENTRY.len() + tag.len()),
            ),
            (
                format!("/{post}/v1/"),
                file(html, published, ENTRY.len() + tag.len()),
            ),
            (
                format!("/{about}/v1/other.html"),
                file(html, published, OTHER.len() + tag.len()),
            ),
            (format!("/{about}/v1/style.css"), file(css, published, 3)),
        ] {
            for query in ["", "?print=1"] {
                let (status, headers, body) = blog.page(&format!("{path}{query}")).await;
                assert_eq!(status, StatusCode::OK, "{path}{query}");
                assert_eq!(stable(headers), expected, "{path}{query}");
                assert!(!body.contains("print.js"), "{path}{query}");
            }
        }
        for id in [post, about] {
            let mut expected = file(html, "no-store", ENTRY.len() + tag.len());
            expected.extend(header_set(&[("x-robots-tag", "noindex, nofollow")]));
            for query in ["", "?print=1"] {
                let path = format!("{}{query}", preview(id, "index.html"));
                let (status, headers, body) = blog.page(&path).await;
                assert_eq!(status, StatusCode::OK, "{path}");
                assert_eq!(stable(headers), expected, "{path}");
                assert!(!body.contains("print.js"), "{path}");
            }
        }

        // Refusals and errors.
        let missing = isolated(&[
            ("cache-control", "no-store"),
            ("content-length", "9"),
            ("content-type", "text/plain; charset=utf-8"),
        ]);
        for path in [
            "/nowhere?print=1".to_string(),
            format!("/{about}/v1/nope.html?print=1"),
            format!("/{about}/v2/index.html?print=1"),
            format!("/{about}/v1/%ff?print=1"),
            "/t/bad/index.html?print=1".to_string(),
        ] {
            let (status, headers, _) = blog.page(&path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            let mut headers = stable(headers);
            headers.remove("x-robots-tag");
            assert_eq!(headers, missing, "{path}");
        }
        let entry = format!("{}/{about}/v1/index.html?print=1", blog.base);
        let post_reply = send(&blog.app, Method::POST, blog.pages, &entry, &[], "", None).await;
        assert_eq!(post_reply.0, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(post_reply.1["content-security-policy"], blog.csp);

        // There is no 304 here: no response has a validator.
        let any = [("if-none-match", b"*".as_slice())];
        let path = format!("{}/{about}/v1/index.html", blog.base);
        let (status, headers, _) = get_with(&blog.app, blog.pages, &path, &any).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key("etag") && !headers.contains_key("last-modified"));

        sqlx::query("ALTER TABLE html_page_versions RENAME TO gone")
            .execute(&blog.app.db.write)
            .await
            .unwrap();
        let path = format!("/{about}/v1/index.html?print=1");
        let (status, headers, _) = blog.page(&path).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(headers["content-security-policy"], blog.csp);
        assert_eq!(headers["cache-control"], "no-store");
    }
}
