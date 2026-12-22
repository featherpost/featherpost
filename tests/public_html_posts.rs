//! HTML posts on the public site: embedded in the theme's post page or
//! full screen, in lists, search, tags, the feed and the sitemap, and in
//! previews; plus the guards that keep the rich-text paths away from them.

mod common;

use axum::http::{Method, StatusCode};
use base64::Engine;
use bytes::Bytes;
use common::*;
use featherpost::repo;
use featherpost::security::preview::sign;
use featherpost::services::html_posts::{self, DisplayMode};
use featherpost::services::posts::{self, Draft};
use featherpost::services::staging;
use featherpost::services::{ServiceError, users::User};
use featherpost::web::frame::{LISTENER_JS, listener_hash};
use sha2::{Digest, Sha256};

const BLOG: &str = "blog.example.com";
const PAGES: &str = "pages.example.com";
const PUBLIC_CSP: &str = "default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; font-src 'self'; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'";
const SANDBOX: &str = r#"sandbox="allow-scripts allow-popups allow-forms""#;

/// Words of the entry page: enough for a 3-minute read (450 words).
fn page_body() -> String {
    let words = "lorem ipsum dolor sit amet consectetur adipiscing elit nunc ".repeat(50);
    format!(
        "<!doctype html><html><head><title>Demo &amp; page</title>\
         <script>var secret = 'scripted';</script></head>\
         <body><h1>Zebracorn heading</h1><p>{words}</p></body></html>"
    )
}

async fn user(app: &TestApp) -> User {
    services_admin(app).await;
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn services_admin(app: &TestApp) {
    if repo::users::count(&app.db.read).await.unwrap() == 0 {
        featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
            .await
            .unwrap();
    }
}

async fn draft(app: &TestApp) -> i64 {
    let user = user(app).await;
    html_posts::create(
        &app.state.html_parts(),
        &user,
        "demo.html",
        Bytes::from(page_body()),
        staging::upload_permit().await,
    )
    .await
    .unwrap()
}

async fn published(app: &TestApp) -> i64 {
    let id = draft(app).await;
    let user = user(app).await;
    posts::publish(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    id
}

async fn text_post(app: &TestApp, title: &str) -> i64 {
    let user = user(app).await;
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "Plain body"}]}
    ]})
    .to_string();
    let id = posts::create_with(
        &app.db,
        &user,
        &Draft {
            title,
            summary: "",
            slug: None,
            content_json: &content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    id
}

async fn single_app() -> TestApp {
    app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)]).await
}

fn hash_of(script: &str) -> String {
    let digest = Sha256::digest(script.as_bytes());
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

/// The public CSP of a page embedding an HTML post.
fn embedded_csp(frame_source: &str) -> String {
    PUBLIC_CSP
        .replace(
            "script-src 'none'",
            &format!("script-src {}", hash_of(LISTENER_JS)),
        )
        .replace(
            "https://player.vimeo.com;",
            &format!("https://player.vimeo.com {frame_source};"),
        )
}

fn frame_markup(src: &str) -> String {
    format!(
        r#"<div class="fp-html-frame"><iframe src="{src}" {SANDBOX} loading="lazy" referrerpolicy="no-referrer" title="Demo &amp; page"></iframe></div><script>{LISTENER_JS}</script>"#
    )
}

#[test]
fn the_csp_hash_is_the_hash_of_the_listener_bytes() {
    assert_eq!(listener_hash(), hash_of(LISTENER_JS));
    // It checks its source, the message kind and clamps the height.
    for needle in [
        "event.source",
        "contentWindow",
        "featherpost",
        "\"height\"",
        "isFinite",
        "300",
        "20000",
        "style.height",
    ] {
        assert!(LISTENER_JS.contains(needle), "{needle}");
    }
    assert!(!LISTENER_JS.contains("</script"));
}

#[tokio::test]
async fn split_embedded_post_shows_the_frame_with_its_own_csp() {
    let app = split_app().await;
    let id = published(&app).await;
    let page = get(&app, BLOG, "/posts/demo-page").await;
    assert_eq!(page.0, StatusCode::OK, "{}", page.2);
    let src = format!("https://{PAGES}/{id}/v1/index.html");
    assert!(page.2.contains(&frame_markup(&src)), "{}", page.2);
    assert!(!page.2.contains("allow-same-origin"));
    assert!(
        !page.2.contains("scripted"),
        "the page's own script stays inside"
    );
    // The built-in theme links to the page itself.
    assert!(
        page.2
            .contains(&format!(r#"<a class="html-fullscreen" href="{src}""#)),
        "{}",
        page.2
    );
    assert!(page.2.contains("Open full screen"));
    // Reading time from the entry page's 450 words.
    assert!(page.2.contains("3 min read"), "{}", page.2);
    let csp = &page.1["content-security-policy"];
    assert_eq!(csp, &embedded_csp(&format!("https://{PAGES}")));
    assert!(!csp.contains("script-src 'self'"));
    assert_eq!(page.1["cache-control"], "no-cache");

    // The page the frame points at answers.
    let framed = get(&app, PAGES, &format!("/{id}/v1/index.html")).await;
    assert_eq!(framed.0, StatusCode::OK);
}

#[tokio::test]
async fn a_cached_html_post_page_keeps_its_csp() {
    let app = split_app().await;
    published(&app).await;
    let first = get(&app, BLOG, "/posts/demo-page").await;
    let csp = embedded_csp(&format!("https://{PAGES}"));
    assert_eq!(first.1["content-security-policy"], csp);
    assert!(app.state.pages.bytes() > 0, "the page was cached");
    let hit = get(&app, BLOG, "/posts/demo-page").await;
    assert_eq!(hit.0, StatusCode::OK);
    assert_eq!(hit.2, first.2);
    assert_eq!(hit.1["content-security-policy"], csp);
    let etag = first.1["etag"].clone();
    let revalidated = get_with(
        &app,
        BLOG,
        "/posts/demo-page",
        &[("if-none-match", etag.as_bytes())],
    )
    .await;
    assert_eq!(revalidated.0, StatusCode::NOT_MODIFIED);
    assert_eq!(revalidated.1["content-security-policy"], csp);
    // Other pages served from the cache keep the plain policy.
    get(&app, BLOG, "/").await;
    let home = get(&app, BLOG, "/").await;
    assert_eq!(home.1["content-security-policy"], PUBLIC_CSP);
}

#[tokio::test]
async fn single_mode_frames_the_same_origin_path() {
    let app = single_app().await;
    let id = published(&app).await;
    let page = get(&app, BLOG, "/posts/demo-page").await;
    assert_eq!(page.0, StatusCode::OK);
    assert!(
        page.2
            .contains(&frame_markup(&format!("/p/{id}/v1/index.html"))),
        "{}",
        page.2
    );
    assert_eq!(page.1["content-security-policy"], embedded_csp("'self'"));
}

#[tokio::test]
async fn fullscreen_post_is_a_bare_page() {
    let app = split_app().await;
    let id = published(&app).await;
    let user = user(&app).await;
    html_posts::set_display_mode(&app.state.html_parts(), &user, id, DisplayMode::Fullscreen)
        .await
        .unwrap();
    let page = get(&app, BLOG, "/posts/demo-page").await;
    assert_eq!(page.0, StatusCode::OK, "{}", page.2);
    let body = &page.2;
    assert!(body.starts_with("<!doctype html>"), "{body}");
    assert!(body.contains(r#"<html lang="en">"#));
    assert!(body.contains("<title>Demo &amp; page</title>"), "{body}");
    assert!(body.contains(r#"<a class="fp-site" href="/">"#), "{body}");
    assert!(body.contains("Demo &amp; page</span>"), "{body}");
    let src = format!("https://{PAGES}/{id}/v1/index.html");
    assert!(
        body.contains(&format!(
            r#"<iframe src="{src}" {SANDBOX} referrerpolicy="no-referrer" title="Demo &amp; page"></iframe>"#
        )),
        "{body}"
    );
    assert!(!body.contains("<script"), "no script on the bare page");
    assert!(!body.contains("/assets/default/"), "not a theme page");
    let csp = &page.1["content-security-policy"];
    assert_eq!(
        csp,
        &PUBLIC_CSP.replace(
            "https://player.vimeo.com;",
            &format!("https://player.vimeo.com https://{PAGES};")
        )
    );
    assert_eq!(page.1["cache-control"], "no-cache");
    assert!(page.1.contains_key("etag"));
    // From the cache, same policy.
    let hit = get(&app, BLOG, "/posts/demo-page").await;
    assert_eq!(&hit.1["content-security-policy"], csp);
    assert_eq!(hit.2, page.2);

    // The site language sets the page language.
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
    app.state.pages.clear();
    let vi = get(&app, BLOG, "/posts/demo-page").await;
    assert!(vi.2.contains(r#"<html lang="vi">"#));
}

#[tokio::test]
async fn other_public_pages_keep_script_src_none() {
    let app = split_app().await;
    published(&app).await;
    text_post(&app, "Plain post").await;
    for path in [
        "/posts/plain-post",
        "/",
        "/posts",
        "/search?q=zebracorn",
        "/nope",
    ] {
        let reply = get(&app, BLOG, path).await;
        assert_eq!(reply.1["content-security-policy"], PUBLIC_CSP, "{path}");
        assert!(!reply.2.contains("<script"), "{path}");
    }
}

#[tokio::test]
async fn drafts_and_trashed_html_posts_are_not_found() {
    let app = split_app().await;
    let id = draft(&app).await;
    let page = get(&app, BLOG, "/posts/demo-page").await;
    assert_eq!(page.0, StatusCode::NOT_FOUND);
    assert_eq!(page.1["content-security-policy"], PUBLIC_CSP);
    assert!(!page.2.contains("<iframe"));
    let user = user(&app).await;
    posts::publish(&app.db, &user, id).await.unwrap();
    posts::trash(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    let page = get(&app, BLOG, "/posts/demo-page").await;
    assert_eq!(page.0, StatusCode::NOT_FOUND);
    let feed = get(&app, BLOG, "/feed.xml").await;
    assert!(!feed.2.contains("demo-page"));
}

#[tokio::test]
async fn lists_search_tags_feed_and_sitemap_include_html_posts() {
    let app = split_app().await;
    let id = published(&app).await;
    {
        let mut conn = app.db.write.acquire().await.unwrap();
        let tag = repo::tags::upsert(&mut *conn, "demos", "Demos")
            .await
            .unwrap();
        repo::tags::set_for_post(&mut conn, id, &[tag])
            .await
            .unwrap();
    }
    app.state.pages.clear();

    // The excerpt of the entry page stands in for the missing summary.
    let excerpt_start = "heading lorem ipsum dolor sit amet";
    for path in ["/", "/posts", "/tags/demos", "/search?q=zebracorn"] {
        let reply = get(&app, BLOG, path).await;
        assert_eq!(reply.0, StatusCode::OK, "{path}");
        assert!(reply.2.contains("/posts/demo-page"), "{path}");
        assert!(reply.2.contains("Demo &amp; page"), "{path}");
        assert!(reply.2.contains(excerpt_start), "{path}: {}", reply.2);
        assert!(reply.2.contains("3 min read"), "{path}");
        assert!(
            reply
                .2
                .contains("<span class=\"kind-chip\">HTML page</span>"),
            "{path}"
        );
    }
    let tags = get(&app, BLOG, "/tags").await;
    assert!(tags.2.contains("/tags/demos"));

    let feed = get(&app, BLOG, "/feed.xml").await;
    assert_eq!(feed.0, StatusCode::OK);
    assert!(
        feed.2
            .contains(&format!("<link>https://{BLOG}/posts/demo-page</link>")),
        "{}",
        feed.2
    );
    let start = feed.2.find("<description>Zebracorn").expect("excerpt");
    let end = start + feed.2[start..].find("</description>").unwrap();
    let description = &feed.2[start + "<description>".len()..end];
    assert!(description.chars().count() <= 300, "{description}");
    // Cut at a word boundary.
    let words = "Zebracorn heading lorem ipsum dolor sit amet consectetur adipiscing elit nunc";
    assert!(
        description
            .split(' ')
            .all(|w| words.split(' ').any(|k| k == w)),
        "{description}"
    );
    assert!(!feed.2.contains("<iframe"), "no frame in feed readers");
    assert!(!feed.2.contains("scripted"));
    assert!(feed.2.contains("<category>Demos</category>"));

    let sitemap = get(&app, BLOG, "/sitemap.xml").await;
    assert!(
        sitemap
            .2
            .contains(&format!("<loc>https://{BLOG}/posts/demo-page</loc>"))
    );
}

#[tokio::test]
async fn a_summary_wins_over_the_excerpt() {
    let app = split_app().await;
    let id = published(&app).await;
    sqlx::query("UPDATE posts SET summary = 'Hand written' WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    app.state.pages.clear();
    let home = get(&app, BLOG, "/").await;
    assert!(home.2.contains("Hand written"));
    assert!(!home.2.contains("Zebracorn heading lorem"));
    let feed = get(&app, BLOG, "/feed.xml").await;
    assert!(feed.2.contains("<description>Hand written</description>"));
}

#[tokio::test]
async fn preview_frames_a_signed_page_url() {
    let app = split_app().await;
    let id = draft(&app).await;
    let token = sign(
        &app.state.preview_key,
        id,
        jiff::Timestamp::now().as_second() + 600,
    );
    let page = get(&app, BLOG, &format!("/preview/{token}")).await;
    assert_eq!(page.0, StatusCode::OK, "{}", page.2);
    assert_eq!(page.1["cache-control"], "no-store");
    assert_eq!(page.1["x-robots-tag"], "noindex, nofollow");
    let prefix = format!(r#"<div class="fp-html-frame"><iframe src="https://{PAGES}/t/"#);
    let at = page.2.find(&prefix).expect("a signed frame");
    let src_start = at + prefix.len() - format!("https://{PAGES}/t/").len();
    let src_end = src_start + page.2[src_start..].find('"').unwrap();
    let src = &page.2[src_start..src_end];
    assert!(src.ends_with("/index.html"), "{src}");
    assert!(page.2.contains(&format!("<script>{LISTENER_JS}</script>")));
    // The theme's "Open full screen" link opens the same signed page, not the
    // public URL (which is a 404 while the post is a draft).
    assert!(
        page.2
            .contains(&format!(r#"<a class="html-fullscreen" href="{src}""#)),
        "{}",
        page.2
    );
    assert!(!page.2.contains(&format!("https://{PAGES}/{id}/v1/")));
    let csp = &page.1["content-security-policy"];
    assert!(
        csp.contains(&format!(
            "frame-src https://www.youtube-nocookie.com https://player.vimeo.com https://{PAGES}"
        )),
        "{csp}"
    );
    assert!(
        csp.contains(&format!("script-src {}", hash_of(LISTENER_JS))),
        "{csp}"
    );
    assert!(csp.starts_with("default-src 'none'"), "{csp}");
    // The signed URL serves the draft's page.
    let path = src.strip_prefix(&format!("https://{PAGES}")).unwrap();
    let framed = get(&app, PAGES, path).await;
    assert_eq!(framed.0, StatusCode::OK);
    assert!(framed.2.contains("Zebracorn"));
    // Nothing of a preview is cached.
    assert_eq!(app.state.pages.bytes(), 0);
}

#[tokio::test]
async fn single_mode_preview_frames_a_p_path() {
    let app = single_app().await;
    let id = draft(&app).await;
    let token = sign(
        &app.state.preview_key,
        id,
        jiff::Timestamp::now().as_second() + 600,
    );
    let page = get(&app, BLOG, &format!("/preview/{token}")).await;
    assert_eq!(page.0, StatusCode::OK);
    assert!(page.2.contains(r#"<iframe src="/p/t/"#), "{}", page.2);
    assert!(
        page.1["content-security-policy"].contains("https://player.vimeo.com 'self'"),
        "{}",
        page.1["content-security-policy"]
    );
}

#[tokio::test]
async fn services_show_html_posts_and_keep_text_paths_away() {
    let app = split_app().await;
    let id = published(&app).await;
    let user = user(&app).await;

    let public = posts::published_by_slug(&app.db, "demo-page")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(public.kind, "html");
    let html = public.html.expect("html view");
    assert_eq!((html.post_id, html.version), (id, 1));
    assert_eq!(html.entry, "index.html");
    assert_eq!(html.mode, DisplayMode::Embedded);
    assert_eq!(public.reading_minutes, 3);
    assert!(public.body_text.starts_with("Zebracorn heading"));

    let preview = posts::preview(&app.db, id, jiff::Timestamp::now())
        .await
        .unwrap();
    assert_eq!(preview.kind, "html");
    assert_eq!(preview.html.unwrap().version, 1);

    let feed = posts::latest_for_feed(&app.db, 10).await.unwrap();
    assert_eq!(feed.len(), 1);
    assert_eq!(feed[0].kind, "html");

    assert!(matches!(
        posts::get_for_edit(&app.db, &admin_reader(), id).await,
        Err(ServiceError::NotFound)
    ));
    let content = r#"{"type":"doc","content":[]}"#;
    let save = posts::save(
        &app.db,
        &user,
        id,
        &Draft {
            title: "x",
            summary: "",
            slug: None,
            content_json: content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await;
    assert!(matches!(save, Err(ServiceError::NotFound)), "{save:?}");
    let autosave = posts::autosave(&app.db, &user, id, "x", content).await;
    assert!(
        matches!(autosave, Err(ServiceError::NotFound)),
        "{autosave:?}"
    );
    let restore = posts::restore_revision(&app.db, &user, id, 1).await;
    assert!(
        matches!(restore, Err(ServiceError::NotFound)),
        "{restore:?}"
    );
    let revisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM post_revisions WHERE post_id = ?")
            .bind(id)
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(revisions, 0, "no rich-text revision was added");

    // The life cycle still works.
    posts::unpublish(&app.db, &user, id).await.unwrap();
    posts::trash(&app.db, &user, id).await.unwrap();
    posts::restore(&app.db, &user, id).await.unwrap();
}

#[tokio::test]
async fn the_editor_and_the_autosave_api_refuse_html_posts() {
    let app = app_with(&[]).await;
    let id = draft(&app).await;
    let cookie = signed_in(&app).await;
    let editor = get_with(
        &app,
        "localhost",
        &format!("/admin/posts/{id}/edit"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    // The editor sends an HTML post to its own admin page.
    assert_eq!(editor.0, StatusCode::SEE_OTHER);
    assert_eq!(editor.1["location"], format!("/admin/posts/{id}/html"));
    let reply = send(
        &app,
        Method::POST,
        "localhost",
        &format!("/api/v1/posts/{id}/autosave"),
        &[
            ("content-type", b"application/json"),
            ("cookie", cookie.as_bytes()),
            ("x-csrf-token", CSRF.as_bytes()),
            ("origin", b"http://localhost"),
        ],
        r#"{"title":"x","content_json":{"type":"doc","content":[]}}"#,
        None,
    )
    .await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND, "{}", reply.2);
}

#[tokio::test]
async fn versions_store_word_count_and_excerpt() {
    let app = split_app().await;
    let id = published(&app).await;
    let user = user(&app).await;
    html_posts::add_version(
        &app.state.html_parts(),
        &user,
        id,
        "short.html",
        Bytes::from_static(b"<title>x</title><p>Just a few words here</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let versions = html_posts::versions(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(versions[0].word_count, 5);
    assert_eq!(versions[0].excerpt, "Just a few words here");
    assert_eq!(versions[1].word_count, 452);
    assert!(versions[1].excerpt.chars().count() <= 300);
    let home = get(&app, BLOG, "/").await;
    assert!(home.2.contains("Just a few words here"));
    assert!(home.2.contains("1 min read"));
    // A rollback shows the stored values of that version again.
    html_posts::rollback(&app.state.html_parts(), &user, id, 1)
        .await
        .unwrap();
    let home = get(&app, BLOG, "/").await;
    assert!(home.2.contains("3 min read"));
    assert!(home.2.contains("Zebracorn heading"));
}
