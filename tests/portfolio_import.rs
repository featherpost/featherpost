//! Uploading the portfolio's content: the import with `target=portfolio`.

mod common;

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::html_posts::{self, DisplayMode, HtmlMeta};
use featherpost::services::import::Target;
use featherpost::services::posts;
use featherpost::services::users::User;

const HOST: &str = "localhost";
const STEP_ONE: &str = "/admin/import?target=portfolio";
const FIRST: &[u8] = b"<title>An Nguyen</title><p>One</p>";
const SECOND: &[u8] = b"<title>An, engineer</title><p>Two</p>";

async fn admin(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn upload(app: &TestApp, cookie: &str, name: &str, bytes: &[u8]) -> Reply {
    post_multipart(app, HOST, STEP_ONE, cookie, Some(CSRF), name, bytes).await
}

fn location(reply: &Reply) -> &str {
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    &reply.1["location"]
}

async fn submit(app: &TestApp, cookie: &str, path: &str) -> Reply {
    let page: Option<i64> =
        sqlx::query_scalar("SELECT id FROM posts WHERE placement = 'portfolio'")
            .fetch_optional(&app.db.read)
            .await
            .unwrap();
    let body = format!("_csrf={CSRF}&page={}", page.unwrap_or(0));
    post_form_from(app, HOST, path, cookie, &body, &[], None).await
}

async fn page(app: &TestApp, cookie: &str, path: &str) -> String {
    let (status, _, body) = get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

#[tokio::test]
async fn first_a_draft_then_versions_of_it() {
    let app = portfolio_app().await;
    let cookie = signed_in(&app).await;
    let step_one = page(&app, &cookie, STEP_ONE).await;
    assert!(step_one.contains("Content of the portfolio"), "{step_one}");
    assert!(step_one.contains(r#"class="back-link" href="/admin/portfolio""#));
    assert!(!step_one.contains(".md"), "HTML only: {step_one}");

    let report = location(&upload(&app, &cookie, "me.html", FIRST).await).to_string();
    let body = page(&app, &cookie, &report).await;
    assert!(body.contains("Use for the portfolio"), "{body}");
    assert!(body.contains(r#"href="/admin/portfolio" aria-current="page""#));
    let reply = submit(&app, &cookie, &format!("{report}/confirm")).await;
    assert_eq!(location(&reply), "/admin/portfolio?saved=replaced");
    let first = repo::portfolio::find_post(&app.db.read)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (first.kind.as_str(), first.status.as_str()),
        ("html", "draft")
    );
    assert_eq!(
        (first.title.as_str(), first.slug.as_deref()),
        ("An Nguyen", None)
    );
    assert!(
        page(&app, &cookie, "/admin/portfolio")
            .await
            .contains("me.html")
    );

    submit(&app, &cookie, "/admin/portfolio/publish").await;
    let report = location(&upload(&app, &cookie, "new.html", SECOND).await).to_string();
    submit(&app, &cookie, &format!("{report}/confirm")).await;
    let second = repo::portfolio::find_post(&app.db.read)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((second.id, second.status.as_str()), (first.id, "published"));
    assert_ne!(
        second.current_html_version_id,
        first.current_html_version_id
    );
    let (_, _, public) = get(&app, PORTFOLIO_HOST, "/").await;
    assert!(
        public.contains(&format!("/p/{}/v2/index.html", first.id)),
        "{public}"
    );
    // The About page is another page.
    assert!(
        repo::about::find_post(&app.db.read)
            .await
            .unwrap()
            .is_none()
    );

    let log = page(&app, &cookie, "/admin/audit?kind=portfolio").await;
    assert!(log.contains("Created the portfolio"), "{log}");
}

#[tokio::test]
async fn only_html_is_taken() {
    let app = portfolio_app().await;
    let cookie = signed_in(&app).await;
    let md_zip = zip_of(&[("me.md".into(), b"# Me".to_vec())]);
    for (name, bytes, text) in [
        ("me.md", b"# Me".to_vec(), "The portfolio takes HTML only."),
        ("me.zip", md_zip, "The zip holds no HTML file."),
        ("cv.pdf", b"%PDF-1.4".to_vec(), "cv.pdf is a PDF."),
        ("cv.docx", b"PK".to_vec(), "Choose an .html or .zip file."),
    ] {
        let reply = upload(&app, &cookie, name, &bytes).await;
        assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        assert!(reply.2.contains(text), "{name}: {}", reply.2);
    }
    assert!(
        repo::portfolio::find_post(&app.db.read)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn cancel_returns_and_an_editor_finds_nothing() {
    let app = portfolio_app().await;
    let cookie = signed_in(&app).await;
    let report = location(&upload(&app, &cookie, "me.html", FIRST).await).to_string();
    // Step 1 for a post lists it with what it is for.
    let list = page(&app, &cookie, "/admin/import").await;
    assert!(
        list.contains(r#"<span class="chip">Portfolio</span>"#),
        "{list}"
    );
    let reply = submit(&app, &cookie, &format!("{report}/cancel")).await;
    assert_eq!(location(&reply), "/admin/portfolio?saved=cancelled");
    let editor = signed_in_as(&app, "editor").await;
    let headers: &[(&str, &[u8])] = &[("cookie", editor.as_bytes())];
    assert_eq!(
        get_with(&app, HOST, STEP_ONE, headers).await.0,
        StatusCode::NOT_FOUND
    );
    let reply = upload(&app, &editor, "me.html", FIRST).await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND);
}

/// Two first uploads confirmed at once: one page, with both as versions.
#[tokio::test]
async fn two_first_uploads_at_once_make_one_page() {
    let app = portfolio_app().await;
    let cookie = signed_in(&app).await;
    let a = location(&upload(&app, &cookie, "a.html", FIRST).await).to_string();
    let b = location(&upload(&app, &cookie, "b.html", SECOND).await).to_string();
    let (a, b) = (format!("{a}/confirm"), format!("{b}/confirm"));
    let (a, b) = tokio::join!(submit(&app, &cookie, &a), submit(&app, &cookie, &b));
    for reply in [a, b] {
        assert_eq!(location(&reply), "/admin/portfolio?saved=replaced");
    }
    let posts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    let versions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM html_page_versions")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!((posts, versions), (1, 2));
}

/// What a special page refuses, with the portfolio's own words.
#[tokio::test]
async fn post_actions_are_refused() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    let owner = admin(&app).await;
    let now = jiff::Timestamp::now();
    let later = now + std::time::Duration::from_secs(3600);
    let refused = |result: Result<(), ServiceError>| {
        assert!(matches!(
            result,
            Err(ServiceError::Conflict("portfolio_page"))
        ));
    };
    refused(
        posts::schedule(&app.db, &owner, id, later, now)
            .await
            .map(|_| ()),
    );
    refused(posts::trash(&app.db, &owner, id).await.map(|_| ()));
    refused(
        posts::set_cover(&app.db, &owner, id, Some(1))
            .await
            .map(|_| ()),
    );
    let meta = HtmlMeta {
        title: "Me",
        summary: "",
        slug: Some("typed"),
        tags: &["one"],
        mode: DisplayMode::Fullscreen,
    };
    let parts = app.state.html_parts();
    refused(
        html_posts::save_meta(&parts, &owner, id, &meta)
            .await
            .map(|_| ()),
    );
    for (lang, expected) in [
        ("en", "This is now the portfolio"),
        ("vi", "Đây là trang Portfolio"),
    ] {
        let (status, _, body) = post_form_from(
            &app,
            HOST,
            &format!("/admin/posts/{id}/trash"),
            &cookie,
            &format!("_csrf={CSRF}"),
            &[("accept-language", lang.as_bytes())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains(expected), "{lang}: {body}");
        assert!(body.contains(r#"href="/admin/portfolio""#), "{body}");
    }
}

/// An editor cannot reach the page through the routes of posts.
#[tokio::test]
async fn an_editor_cannot_open_or_publish_it() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, false).await;
    for role in ["editor", "author"] {
        let cookie = signed_in_as(&app, role).await;
        let headers: &[(&str, &[u8])] = &[("cookie", cookie.as_bytes())];
        for place in ["html", "edit"] {
            let path = format!("/admin/posts/{id}/{place}");
            let reply = get_with(&app, HOST, &path, headers).await;
            assert_eq!(reply.0, StatusCode::NOT_FOUND, "{role} {place}");
        }
        for action in ["trash", "restore", "purge"] {
            let reply = submit(&app, &cookie, &format!("/admin/posts/{id}/{action}")).await;
            assert_eq!(reply.0, StatusCode::NOT_FOUND, "{role} {action}");
        }
    }
}

/// A new published portfolio beside the deleted one `old`.
async fn html_twin(app: &TestApp, old: i64) -> i64 {
    let cookie = signed_in(app).await;
    let report = location(&upload(app, &cookie, "new.html", SECOND).await).to_string();
    submit(app, &cookie, &format!("{report}/confirm")).await;
    submit(app, &cookie, "/admin/portfolio/publish").await;
    let page = repo::portfolio::find_post(&app.db.read)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(page.id, old);
    page.id
}

/// A deleted portfolio restored while another is published becomes an
/// ordinary draft; the published one stays.
#[tokio::test]
async fn an_old_one_restored_beside_a_new_one_is_a_post() {
    let app = portfolio_app().await;
    let old = portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    let form = format!("_csrf={CSRF}&page={old}");
    let path = "/admin/portfolio/delete";
    location(&post_form_from(&app, HOST, path, &cookie, &form, &[], None).await);
    let new = html_twin(&app, old).await;
    let owner = admin(&app).await;
    posts::restore(&app.db, &owner, old).await.unwrap();
    let post = repo::posts::find(&app.db.read, old).await.unwrap().unwrap();
    assert_eq!(
        (post.placement.as_str(), post.status.as_str()),
        ("post", "draft")
    );
    let page = repo::portfolio::find_post(&app.db.read)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((page.id, page.status.as_str()), (new, "published"));
    assert_eq!(get(&app, PORTFOLIO_HOST, "/").await.0, StatusCode::OK);
}

#[test]
fn each_target_names_its_page() {
    assert_eq!(Target::Post.page(), None);
    assert_eq!(Target::Portfolio.page(), Some(posts::Special::Portfolio));
    assert_eq!(Target::About.page(), Some(posts::Special::About));
}
