//! The headers of every response of the pages origin, in each deploy mode.
//! Only the portfolio's files have a policy of their own: a tab they open
//! is an ordinary one.

mod common;

use std::collections::{BTreeMap, HashMap};

use axum::http::{Method, StatusCode};
use common::*;
use featherpost::services::html_posts;
use featherpost::web::pages;

const HOST: &str = "localhost";
const BLOG: &str = "blog.example.com";
const PAGES: &str = "pages.example.com";

const ENTRY: &str = "<!doctype html><title>CV</title><body><p>An</p></body></html>";
const OTHER: &str = "<!doctype html><body><p>More</p></body></html>";

/// A blog in one deploy mode: the host of its pages routes, their
/// path and the policy of everything below it.
struct Blog {
    app: TestApp,
    pages: &'static str,
    base: &'static str,
    csp: &'static str,
}

async fn blogs() -> [Blog; 3] {
    let own_host = "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'self'";
    let single: &[(&str, &str)] = &[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)];
    let blog = |app, pages, base, csp| Blog {
        app,
        pages,
        base,
        csp,
    };
    [
        blog(app_with(&[]).await, HOST, "/p", own_host),
        blog(app_with(single).await, BLOG, "/p", own_host),
        blog(
            split_app().await,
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

/// A published HTML post that is no special page, with the same files.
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

/// The whole header set of each response. `?print=1`, which once opened the
/// print version, changes nothing.
#[tokio::test]
async fn every_response_has_its_headers() {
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

/// The portfolio's files, the preview's too, have the policy of the others
/// with this one word added; errors about it have the usual one.
#[tokio::test]
async fn only_the_portfolio_opens_ordinary_tabs() {
    let [_, mut single, mut split] = blogs().await;
    single.app = portfolio_app().await;
    single.pages = PORTFOLIO_HOST;
    split.app = split_portfolio_app().await;
    for blog in [single, split] {
        let id = portfolio_post(&blog.app, true).await;
        store_files(&blog.app, id);
        let widened = blog.csp.replace(
            "allow-forms;",
            "allow-forms allow-popups-to-escape-sandbox;",
        );
        assert_ne!(widened, blog.csp);
        // On a host of their own only the page's domain may frame them.
        let public = match blog.base {
            "" => widened.replace(BLOG, PORTFOLIO_HOST),
            _ => widened.clone(),
        };
        let preview = pages::preview_page_url(&blog.app.state, id, 1, "index.html");
        let preview = preview[preview.find("/t/").unwrap()..].to_string();
        for path in [
            format!("/{id}/v1/index.html"),
            format!("/{id}/v1/"),
            format!("/{id}/v1/other.html"),
            format!("/{id}/v1/style.css"),
        ] {
            let (status, headers, _) = blog.page(&path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(headers["content-security-policy"], public, "{path}");
        }
        // The preview is shown by the blog, not on the page's domain.
        let host = if blog.base.is_empty() { PAGES } else { HOST };
        let path = format!("{}{preview}", blog.base);
        let (status, headers, _) = get(&blog.app, host, &path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-security-policy"], widened);
        let (status, headers, _) = blog.page(&format!("/{id}/v1/nope.html")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(headers["content-security-policy"], blog.csp);

        // Deleted: an ordinary hidden post.
        sqlx::query("UPDATE posts SET placement = 'portfolio_old'")
            .execute(&blog.app.db.write)
            .await
            .unwrap();
        let (_, headers, _) = blog.page(&format!("/{id}/v1/index.html")).await;
        assert_eq!(headers["content-security-policy"], blog.csp);
    }
}
