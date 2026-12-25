//! The reader's light/dark button: the press, the cookie and the pages
//! rendered by it, with the page cache and the browser's cache in between.

mod common;

use axum::http::{Method, StatusCode};
use common::*;

const HOST: &str = "localhost";
const DARK: &[(&str, &[u8])] = &[("cookie", b"fp_color_scheme=dark")];
const LIGHT: &[(&str, &[u8])] = &[("cookie", b"fp_color_scheme=light")];
const DARK_PAGE: &str = "<html lang=\"en\" class=\"dark\">";

async fn press(app: &TestApp, host: &str, body: &str) -> Reply {
    post_form(app, host, "/color-scheme", "", body, None).await
}

#[tokio::test]
async fn a_press_is_kept_in_a_cookie_and_returns_to_the_page() {
    let app = app_with(&[]).await;
    let (status, headers, _) = press(&app, HOST, "back=%2Ftags&scheme=dark").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/tags");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(
        headers["set-cookie"],
        "fp_color_scheme=dark; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000"
    );
    // Anything else sets nothing, and never leaves the blog.
    for (body, location) in [
        ("back=%2Ftags&scheme=auto", "/tags"),
        ("back=%2F%2Fevil.example&scheme=", "/"),
        ("back=https%3A%2F%2Fevil.example%2F", "/"),
        ("", "/"),
    ] {
        let (status, headers, _) = press(&app, HOST, body).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(headers["location"], location, "{body}");
        assert!(!headers.contains_key("set-cookie"), "{body}");
    }
    let huge = format!("back=%2F{}&scheme=dark", "a".repeat(10_000));
    let (status, _, _) = press(&app, HOST, &huge).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

/// The browser revalidates the light page it kept: it must get the dark one,
/// not a `304`, although both copies are in the server's page cache.
#[tokio::test]
async fn the_page_changes_after_a_press_despite_the_caches() {
    let app = app_with(&[]).await;
    let (_, first, light) = get(&app, HOST, "/tags").await;
    assert!(!light.contains(DARK_PAGE), "{light}");
    assert_eq!(first["vary"], "Cookie");
    let etag = first["etag"].clone();

    // Twice: rendered, then from the page cache.
    for _ in 0..2 {
        let kept = [DARK[0], ("if-none-match", etag.as_bytes())];
        let (status, headers, dark) = get_with(&app, HOST, "/tags", &kept).await;
        assert_eq!(status, StatusCode::OK);
        assert!(dark.contains(DARK_PAGE), "{dark}");
        assert_ne!(headers["etag"], etag);
        let kept = [DARK[0], ("if-none-match", headers["etag"].as_bytes())];
        let (status, headers, _) = get_with(&app, HOST, "/tags", &kept).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert_eq!(headers["vary"], "Cookie");
    }
    // Other readers keep theirs, and a made-up value is no choice.
    let made_up: &[(&str, &[u8])] = &[("cookie", b"fp_color_scheme=x\"><b>")];
    for extra in [&[][..], LIGHT, made_up] {
        let (_, _, page) = get_with(&app, HOST, "/tags", extra).await;
        assert!(!page.contains(DARK_PAGE), "{page}");
        assert!(!page.contains("><b>"), "{page}");
    }
}

#[tokio::test]
async fn every_kind_of_page_follows_the_choice() {
    let app = app_with(&[]).await;
    for (path, back) in [
        ("/", "/"),
        ("/posts", "/posts"),
        ("/tags", "/tags"),
        ("/search", "/search"),
        // Every 404 is the same page, whatever path was asked for.
        ("/no-such-page", "/"),
    ] {
        let (_, _, page) = get_with(&app, HOST, path, DARK).await;
        assert!(page.contains(DARK_PAGE), "{path}: {page}");
        assert!(
            page.contains(&format!("name=\"back\" value=\"{back}\"")),
            "{path}: {page}"
        );
    }
    // The results of a search are not lost.
    let (_, _, page) = get(&app, HOST, "/search?q=ha+noi&utm=x").await;
    assert!(
        page.contains("name=\"back\" value=\"/search?q=ha+noi\""),
        "{page}"
    );
    // The feed is one document for everyone.
    let (_, headers, _) = get_with(&app, HOST, "/feed.xml", DARK).await;
    assert!(!headers.contains_key("vary"));
}

/// The button is part of the blog: neither the admin host nor a `GET` has it.
#[tokio::test]
async fn only_the_blog_takes_the_press() {
    let app = split_app().await;
    let (status, headers, _) = press(&app, "blog.example.com", "back=%2F&scheme=light").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers["set-cookie"].contains("; Secure;"));
    let (_, headers, _) = press(&app, "admin.example.com", "back=%2F&scheme=light").await;
    assert!(
        !headers
            .get("set-cookie")
            .is_some_and(|c| c.contains("fp_color_scheme"))
    );
    let (status, headers, _) = send(
        &app,
        Method::GET,
        "blog.example.com",
        "/color-scheme",
        &[],
        "",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(!headers.contains_key("set-cookie"));
}
