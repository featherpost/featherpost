//! Serving the files of HTML posts from the pages origin: the pages host in
//! split mode, `/p/` in single and local mode (web::pages).

mod common;

use axum::http::StatusCode;
use bytes::Bytes;
use common::*;
use featherpost::repo;
use featherpost::security::preview;
use featherpost::services::html_posts;
use featherpost::services::posts;
use featherpost::services::staging;
use featherpost::services::users::User;
use featherpost::web::pages;

const PAGES: &str = "pages.example.com";
const BLOG: &str = "blog.example.com";
const SPLIT_CSP: &str =
    "sandbox allow-scripts allow-popups allow-forms; frame-ancestors https://blog.example.com";
const SANDBOX_CSP: &str = "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'self'";
const PUBLISHED: &str = "public, max-age=300";

const INDEX: &str = "<!doctype html><title>T</title><body><p>Hello</p>\
<script>let s = '</body>';</script></BODY></html>";

async fn single_app() -> TestApp {
    app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)]).await
}

async fn user(app: &TestApp) -> User {
    let id = repo::users::insert(&app.db.write, "a@example.com", "A", None)
        .await
        .unwrap();
    repo::users::find_by_id(&app.db.read, id)
        .await
        .unwrap()
        .unwrap()
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        w.start_file(*name, opts).unwrap();
        std::io::Write::write_all(&mut w, data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn bundle() -> Vec<u8> {
    zip_of(&[
        ("index.html", INDEX.as_bytes()),
        ("style.css", b"body{color:red}"),
        ("app.js", b"console.log(1)"),
        ("img/dot.png", b"not really a png"),
        ("docs/index.html", b"<p>docs</p>"),
        ("data.weird.json", b"{}"),
        ("my page.htm", b"<p>space</p>"),
    ])
}

/// A draft HTML post made from [`bundle`]; returns its ID.
async fn draft(app: &TestApp, user: &User) -> i64 {
    html_posts::create(
        &app.state.html_parts(),
        user,
        "site.zip",
        Bytes::from(bundle()),
        staging::upload_permit().await,
    )
    .await
    .unwrap()
}

async fn published(app: &TestApp, user: &User) -> i64 {
    let id = draft(app, user).await;
    posts::publish(&app.db, user, id).await.unwrap();
    id
}

fn header<'a>(reply: &'a Reply, name: &str) -> &'a str {
    reply.1.get(name).map(String::as_str).unwrap_or_default()
}

/// The isolation headers every pages response carries.
fn assert_isolated(reply: &Reply, csp: &str, what: &str) {
    assert_eq!(header(reply, "content-security-policy"), csp, "{what}");
    assert_eq!(header(reply, "referrer-policy"), "no-referrer", "{what}");
    assert_eq!(header(reply, "x-content-type-options"), "nosniff", "{what}");
    // A sandboxed page (origin `null`) reads its own files with `fetch`.
    assert_eq!(header(reply, "access-control-allow-origin"), "*", "{what}");
}

fn assert_not_found(reply: &Reply, csp: &str, what: &str) {
    assert_eq!(reply.0, StatusCode::NOT_FOUND, "{what}");
    assert_eq!(header(reply, "cache-control"), "no-store", "{what}");
    assert!(!reply.2.contains("Hello"), "{what}");
    assert_isolated(reply, csp, what);
}

#[tokio::test]
async fn split_serves_the_current_version_of_a_published_post() {
    let app = split_app().await;
    let user = user(&app).await;
    let id = published(&app, &user).await;

    let url = pages::page_url(&app.state.cfg, id, 1, "index.html");
    assert_eq!(url, format!("https://{PAGES}/{id}/v1/index.html"));

    let page = get(&app, PAGES, &format!("/{id}/v1/index.html")).await;
    assert_eq!(page.0, StatusCode::OK);
    assert_isolated(&page, SPLIT_CSP, "index");
    assert_eq!(header(&page, "cache-control"), PUBLISHED);
    assert_eq!(header(&page, "content-type"), "text/html; charset=utf-8");
    assert!(page.2.contains("<p>Hello</p>"));

    // The empty path is the entry file.
    let entry = get(&app, PAGES, &format!("/{id}/v1/")).await;
    assert_eq!(entry.0, StatusCode::OK);
    assert_eq!(entry.2, page.2);

    for (path, content_type, body) in [
        ("style.css", "text/css; charset=utf-8", "body{color:red}"),
        ("app.js", "text/javascript", "console.log(1)"),
        ("img/dot.png", "image/png", "not really a png"),
        ("data.weird.json", "application/json", "{}"),
    ] {
        let reply = get(&app, PAGES, &format!("/{id}/v1/{path}")).await;
        assert_eq!(reply.0, StatusCode::OK, "{path}");
        assert_eq!(header(&reply, "content-type"), content_type, "{path}");
        assert_eq!(header(&reply, "cache-control"), PUBLISHED, "{path}");
        assert_eq!(header(&reply, "content-length"), body.len().to_string());
        assert_eq!(header(&reply, "accept-ranges"), "none", "{path}");
        assert_eq!(reply.2, body, "{path}: served as stored, nothing injected");
        assert_isolated(&reply, SPLIT_CSP, path);
    }
    assert_eq!(header(&page, "accept-ranges"), "none", "html");
    // No range support: a range request gets the whole file.
    let ranged = get_with(
        &app,
        PAGES,
        &format!("/{id}/v1/style.css"),
        &[("range", b"bytes=0-3")],
    )
    .await;
    assert_eq!(ranged.0, StatusCode::OK);
    assert_eq!(ranged.2, "body{color:red}");

    // A folder path serves its index; a percent-encoded name is decoded once.
    let docs = get(&app, PAGES, &format!("/{id}/v1/docs/")).await;
    assert_eq!(docs.0, StatusCode::OK);
    assert!(docs.2.starts_with("<p>docs</p>"));
    let spaced = get(&app, PAGES, &format!("/{id}/v1/my%20page.htm")).await;
    assert_eq!(spaced.0, StatusCode::OK);
    assert!(spaced.2.starts_with("<p>space</p>"));
    let missing = get(&app, PAGES, &format!("/{id}/v1/nope.css")).await;
    assert_not_found(&missing, SPLIT_CSP, "missing file");
}

#[tokio::test]
async fn html_gets_the_resize_script_once_before_the_last_body_end() {
    let app = split_app().await;
    let user = user(&app).await;
    let id = published(&app, &user).await;
    let page = get(&app, PAGES, &format!("/{id}/v1/index.html")).await;
    let tag = "<script src=\"/_featherpost/resize.js\"></script>";
    assert_eq!(page.2.matches(tag).count(), 1, "{}", page.2);
    assert!(
        page.2.ends_with(&format!("{tag}</BODY></html>")),
        "{}",
        page.2
    );
    // The `</body>` inside the page's own script is left alone.
    assert!(page.2.contains("let s = '</body>';"));
    // No `</body>`: appended at the end.
    let docs = get(&app, PAGES, &format!("/{id}/v1/docs/index.html")).await;
    assert_eq!(docs.2, format!("<p>docs</p>{tag}"));

    let single = single_app().await;
    let user = self::user(&single).await;
    let id = published(&single, &user).await;
    let page = get(&single, BLOG, &format!("/p/{id}/v1/index.html")).await;
    let tag = "<script src=\"/p/_featherpost/resize.js\"></script>";
    assert_eq!(page.2.matches("<script src=").count(), 1);
    assert!(
        page.2.ends_with(&format!("{tag}</BODY></html>")),
        "{}",
        page.2
    );
}

#[tokio::test]
async fn single_and_local_serve_under_p_with_the_sandbox_policy() {
    for app in [single_app().await, app_with(&[]).await] {
        let user = user(&app).await;
        let id = published(&app, &user).await;
        let host = if app.mode == featherpost::config::DeployMode::Local {
            "localhost:3000"
        } else {
            BLOG
        };
        assert_eq!(
            pages::page_url(&app.state.cfg, id, 1, "my page.htm"),
            format!("/p/{id}/v1/my%20page.htm")
        );
        // The public page layers (public CSP, page cache, theme preview)
        // never touch these responses: the header is exactly the sandbox.
        for path in ["index.html", "style.css", ""] {
            let reply = get(&app, host, &format!("/p/{id}/v1/{path}")).await;
            assert_eq!(reply.0, StatusCode::OK, "{path}");
            assert_isolated(&reply, SANDBOX_CSP, path);
            assert_eq!(header(&reply, "cache-control"), PUBLISHED, "{path}");
            assert!(!reply.1.contains_key("etag"), "{path}");
        }
        // Even with a theme preview cookie.
        let token = preview::sign_theme(
            &app.state.preview_key,
            "default",
            jiff::Timestamp::now().as_second() + 600,
        );
        let cookie = format!("fp_theme_preview={token}");
        let reply = get_with(
            &app,
            host,
            &format!("/p/{id}/v1/index.html"),
            &[("cookie", cookie.as_bytes())],
        )
        .await;
        assert_eq!(reply.0, StatusCode::OK);
        assert_isolated(&reply, SANDBOX_CSP, "with a theme preview cookie");
        assert_eq!(header(&reply, "cache-control"), PUBLISHED);

        for path in [
            "/p",
            "/p/",
            "/p/x",
            &format!("/p/{id}"),
            "/p/_featherpost/x",
        ] {
            let reply = get(&app, host, path).await;
            assert_not_found(&reply, SANDBOX_CSP, path);
        }
        // Unlike the public pages, nothing else is served under /p/.
        let resize = get(&app, host, "/p/_featherpost/resize.js").await;
        assert_eq!(resize.0, StatusCode::OK);
        assert_isolated(&resize, SANDBOX_CSP, "resize.js");
    }
}

#[tokio::test]
async fn a_scheduled_post_is_not_public_until_it_is_published() {
    for (app, host, csp, base) in [
        (split_app().await, PAGES, SPLIT_CSP, ""),
        (single_app().await, BLOG, SANDBOX_CSP, "/p"),
    ] {
        let user = user(&app).await;
        let id = draft(&app, &user).await;
        let now = jiff::Timestamp::now();
        let at = now + jiff::SignedDuration::from_hours(1);
        posts::schedule(&app.db, &user, id, at, now).await.unwrap();
        assert_eq!(
            posts::get(&app.db, &admin_reader(), id)
                .await
                .unwrap()
                .status,
            "scheduled"
        );
        let path = format!("{base}/{id}/v1/index.html");
        assert_not_found(&get(&app, host, &path).await, csp, "scheduled");
        assert_not_found(
            &get(&app, host, &format!("{base}/{id}/v1/style.css")).await,
            csp,
            "scheduled asset",
        );

        posts::publish_due(&app.db, at).await.unwrap();
        assert_eq!(get(&app, host, &path).await.0, StatusCode::OK, "{base}");
    }
}

#[tokio::test]
async fn only_the_current_version_of_a_published_live_post_is_public() {
    let app = split_app().await;
    let user = user(&app).await;
    let id = draft(&app, &user).await;
    let v1 = format!("/{id}/v1/index.html");
    assert_not_found(&get(&app, PAGES, &v1).await, SPLIT_CSP, "draft");

    posts::publish(&app.db, &user, id).await.unwrap();
    assert_eq!(get(&app, PAGES, &v1).await.0, StatusCode::OK);

    html_posts::add_version(
        &app.state.html_parts(),
        &user,
        id,
        "p.html",
        Bytes::copy_from_slice(b"<p>2</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    assert_not_found(&get(&app, PAGES, &v1).await, SPLIT_CSP, "old version");
    let v2 = get(&app, PAGES, &format!("/{id}/v2/index.html")).await;
    assert_eq!(v2.0, StatusCode::OK);
    assert!(v2.2.starts_with("<p>2</p>"));

    for path in [
        format!("/{}/v1/index.html", id + 1),
        format!("/{id}/v3/index.html"),
        format!("/{id}/2/index.html"),
        format!("/{id}/v02/index.html"),
        format!("/{id}/v-2/index.html"),
        format!("/{id}/V2/index.html"),
        format!("/0{id}/v2/index.html"),
        format!("/+{id}/v2/index.html"),
        format!("/{id}/v2"),
        "/x/v1/index.html".to_string(),
        "/.tmp-0123456789abcdef/v1/index.html".to_string(),
    ] {
        assert_not_found(&get(&app, PAGES, &path).await, SPLIT_CSP, &path);
    }

    // A text post has no pages.
    let text = posts::create(&app.db, &user).await.unwrap();
    posts::publish(&app.db, &user, text).await.ok();
    let path = format!("/{text}/v1/index.html");
    assert_not_found(&get(&app, PAGES, &path).await, SPLIT_CSP, "text post");

    posts::unpublish(&app.db, &user, id).await.unwrap();
    let path = format!("/{id}/v2/index.html");
    assert_not_found(&get(&app, PAGES, &path).await, SPLIT_CSP, "unpublished");
    posts::publish(&app.db, &user, id).await.unwrap();
    assert_eq!(get(&app, PAGES, &path).await.0, StatusCode::OK);
    posts::trash(&app.db, &user, id).await.unwrap();
    assert_not_found(&get(&app, PAGES, &path).await, SPLIT_CSP, "trashed");
}

#[tokio::test]
async fn a_preview_token_serves_any_version_of_a_live_post() {
    let app = split_app().await;
    let user = user(&app).await;
    let id = draft(&app, &user).await;
    html_posts::add_version(
        &app.state.html_parts(),
        &user,
        id,
        "p.html",
        Bytes::copy_from_slice(b"<p>2</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();

    let url = pages::preview_page_url(&app.state, id, 1, "index.html");
    let prefix = format!("https://{PAGES}/t/");
    let rest = url.strip_prefix(&prefix).expect(&url);
    let (token, entry) = rest.split_once('/').unwrap();
    assert_eq!(entry, "index.html");

    for path in ["index.html", "", "style.css"] {
        let reply = get(&app, PAGES, &format!("/t/{token}/{path}")).await;
        assert_eq!(reply.0, StatusCode::OK, "{path}");
        assert_eq!(header(&reply, "cache-control"), "no-store", "{path}");
        assert_isolated(&reply, SPLIT_CSP, path);
    }
    let page = get(&app, PAGES, &format!("/t/{token}/index.html")).await;
    assert!(
        page.2.contains("<p>Hello</p>"),
        "version 1, not the current one"
    );
    assert!(
        page.2
            .contains("<script src=\"/_featherpost/resize.js\"></script>")
    );

    // Tampered, expired, signed for another post, or another kind of token.
    let now = jiff::Timestamp::now().as_second();
    let key = &app.state.preview_key;
    let mac = token.rsplit('.').next().unwrap();
    let expires = token.split('.').nth(2).unwrap();
    for (what, bad) in [
        ("other version", format!("{id}.2.{expires}.{mac}")),
        ("expired", preview::sign_page(key, id, 1, now - 1)),
        ("too long", preview::sign_page(key, id, 1, now + 7200)),
        ("unknown post", preview::sign_page(key, id + 1, 1, now + 60)),
        ("unknown version", preview::sign_page(key, id, 9, now + 60)),
        ("post token", preview::sign(key, id, now + 60)),
        ("theme token", preview::sign_theme(key, "default", now + 60)),
        ("garbage", "abc".to_string()),
    ] {
        let reply = get(&app, PAGES, &format!("/t/{bad}/index.html")).await;
        assert_not_found(&reply, SPLIT_CSP, what);
    }

    // A trashed post has no preview.
    posts::trash(&app.db, &user, id).await.unwrap();
    let reply = get(&app, PAGES, &format!("/t/{token}/index.html")).await;
    assert_not_found(&reply, SPLIT_CSP, "trashed");

    // Single mode: a path on the same host.
    let single = single_app().await;
    let user = self::user(&single).await;
    let id = draft(&single, &user).await;
    let url = pages::preview_page_url(&single.state, id, 1, "index.html");
    assert!(url.starts_with("/p/t/"), "{url}");
    let reply = get(&single, BLOG, &url).await;
    assert_eq!(reply.0, StatusCode::OK);
    assert_eq!(header(&reply, "cache-control"), "no-store");
    assert_isolated(&reply, SANDBOX_CSP, "single preview");
}

#[tokio::test]
async fn paths_never_leave_the_version_folder() {
    let app = split_app().await;
    let user = user(&app).await;
    let id = published(&app, &user).await;
    // Something worth stealing next to the version folders.
    let pages_dir = app.state.cfg.pages_dir();
    std::fs::write(pages_dir.join("secret.txt"), "Hello secret").unwrap();
    std::fs::write(pages_dir.join(id.to_string()).join("secret.txt"), "Hello").unwrap();

    for path in [
        "../secret.txt",
        "../../secret.txt",
        "%2e%2e/secret.txt",
        "%2E%2E/%2e%2e/secret.txt",
        "..%2fsecret.txt",
        "..%2Fsecret.txt",
        "..%5csecret.txt",
        "..\\secret.txt",
        "img\\dot.png",
        "./index.html",
        "%2e/index.html",
        "img/./dot.png",
        "img//dot.png",
        "img/../index.html",
        "%2Fetc%2Fpasswd",
        "%252e%252e/secret.txt",
        "index.html%00",
        "index.html%00.png",
        "%ff.html",
        "img",
    ] {
        let reply = get(&app, PAGES, &format!("/{id}/v1/{path}")).await;
        assert_not_found(&reply, SPLIT_CSP, path);
    }

    // Defence in depth: a link inside the folder pointing outside is refused.
    #[cfg(unix)]
    {
        let dir = html_posts::version_dir(&pages_dir, id, 1);
        std::os::unix::fs::symlink(pages_dir.join("secret.txt"), dir.join("link.txt")).unwrap();
        let reply = get(&app, PAGES, &format!("/{id}/v1/link.txt")).await;
        assert_not_found(&reply, SPLIT_CSP, "symlink");
    }
}

#[tokio::test]
async fn resize_script_headers() {
    let app = split_app().await;
    let reply = get(&app, PAGES, "/_featherpost/resize.js").await;
    assert_eq!(reply.0, StatusCode::OK);
    assert_eq!(header(&reply, "content-type"), "text/javascript");
    assert_eq!(header(&reply, "cache-control"), "public, max-age=86400");
    assert_isolated(&reply, SPLIT_CSP, "resize.js");
    assert!(reply.2.contains("featherpost"));
    assert!(reply.2.contains("requestAnimationFrame"));
    assert!(reply.2.contains("ResizeObserver"));
    assert!(reply.2.contains("scrollHeight"));

    let single = single_app().await;
    let reply = get(&single, BLOG, "/p/_featherpost/resize.js").await;
    assert_eq!(reply.0, StatusCode::OK);
    assert_eq!(header(&reply, "cache-control"), "public, max-age=86400");
    assert_isolated(&reply, SANDBOX_CSP, "single resize.js");
}

#[tokio::test]
async fn the_split_pages_host_serves_nothing_else() {
    let app = split_app().await;
    for path in [
        "/",
        "/admin",
        "/admin/login",
        "/api/v1/posts",
        "/posts",
        "/feed.xml",
        "/robots.txt",
        "/preview/abc",
        "/p/_featherpost/resize.js",
        "/_featherpost/",
        "/media/x.png",
    ] {
        let reply = get(&app, PAGES, path).await;
        assert_not_found(&reply, SPLIT_CSP, path);
        assert_eq!(header(&reply, "content-type"), "text/plain; charset=utf-8");
    }
    let posted = send(
        &app,
        axum::http::Method::POST,
        PAGES,
        "/admin/login",
        &[],
        "",
        None,
    )
    .await;
    assert_eq!(posted.0, StatusCode::NOT_FOUND);
    assert_isolated(&posted, SPLIT_CSP, "POST");
    assert_eq!(get(&app, PAGES, "/healthz").await.0, StatusCode::OK);
}

#[tokio::test]
async fn the_public_and_admin_hosts_do_not_serve_pages_in_split_mode() {
    let app = split_app().await;
    let user = user(&app).await;
    let id = published(&app, &user).await;
    let token = preview::sign_page(
        &app.state.preview_key,
        id,
        1,
        jiff::Timestamp::now().as_second() + 600,
    );
    for host in [BLOG, "admin.example.com"] {
        for path in [
            format!("/p/{id}/v1/index.html"),
            format!("/{id}/v1/index.html"),
            format!("/p/t/{token}/index.html"),
            format!("/t/{token}/index.html"),
            "/_featherpost/resize.js".to_string(),
            "/p/_featherpost/resize.js".to_string(),
        ] {
            let reply = get(&app, host, &path).await;
            assert_eq!(reply.0, StatusCode::NOT_FOUND, "{host}{path}");
            assert!(!reply.2.contains("Hello"), "{host}{path}");
            assert!(!reply.2.contains("featherpost:"), "{host}{path}");
        }
    }
}
