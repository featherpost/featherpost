//! The About page is for administrators only: every other role meets
//! `NotFound`, and the actions the page cannot take are refused.

mod common;

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::html_posts::{self, DisplayMode, HtmlMeta};
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

const DOC: &str =
    r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"zebra"}]}]}"#;

async fn user(app: &TestApp, name: &str) -> User {
    repo::users::find_by_username(&app.db.read, name)
        .await
        .unwrap()
        .unwrap()
}

async fn admin(app: &TestApp) -> User {
    signed_in(app).await;
    user(app, USERNAME).await
}

/// Make the page `id` a replaced About page, in the trash.
async fn make_old(app: &TestApp, id: i64) {
    repo::about::set_placement(&app.db.write, id, "about_old")
        .await
        .unwrap();
    repo::posts::set_deleted(&app.db.write, id, Some("2026-03-01T00:00:00.000Z"))
        .await
        .unwrap();
}

fn draft<'a>(title: &'a str, slug: Option<&'a str>, tags: &'a [&'a str]) -> Draft<'a> {
    Draft {
        title,
        summary: "",
        slug,
        content_json: DOC,
        tags,
        cover_media_id: None,
    }
}

async fn status(app: &TestApp, method: &str, path: &str, cookie: &str, body: &str) -> u16 {
    let json = path.starts_with("/api/");
    let upload = path.ends_with("/html/versions");
    let boundary = "XfpAboutBoundary";
    let multipart = format!("multipart/form-data; boundary={boundary}");
    let (content_type, token): (&[u8], (&str, &[u8])) = if json {
        (b"application/json", ("x-csrf-token", CSRF.as_bytes()))
    } else if upload {
        (multipart.as_bytes(), ("x-none", b""))
    } else {
        (b"application/x-www-form-urlencoded", ("x-none", b""))
    };
    let body = if json || body.is_empty() && method == "GET" {
        body.to_string()
    } else if upload {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{CSRF}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.html\"\r\n\
             Content-Type: text/html\r\n\r\n<p>x</p>\r\n--{boundary}--\r\n"
        )
    } else {
        format!("_csrf={CSRF}&{body}")
    };
    let origin = b"https://localhost".as_slice();
    let (status, _, _) = send(
        app,
        method.parse().unwrap(),
        "localhost",
        path,
        &[
            ("content-type", content_type),
            ("cookie", cookie.as_bytes()),
            ("origin", origin),
            token,
        ],
        &body,
        None,
    )
    .await;
    status.as_u16()
}

#[tokio::test]
async fn editor_and_author_walk_every_post_route() {
    let app = app_with(&[]).await;
    let editor = signed_in_as(&app, "editor").await;
    let author = signed_in_as(&app, "author").await;
    let author_id = user(&app, "author@example.com").await.id;
    let admin_id = admin(&app).await.id;
    // Only one page is the About page at a time: walk each kind as the
    // page, then as the replaced page, owned by the administrator and by
    // an author (an administrator later demoted).
    let mut wrong = Vec::new();
    for kind in ["text", "html"] {
        let id = about_post(&app, kind, false).await;
        for owner in [admin_id, author_id] {
            sqlx::query("UPDATE posts SET author_id = ?, deleted_at = NULL WHERE id = ?")
                .bind(owner)
                .bind(id)
                .execute(&app.db.write)
                .await
                .unwrap();
            repo::about::set_placement(&app.db.write, id, "about")
                .await
                .unwrap();
            walk(&app, id, &editor, &author, &mut wrong).await;
            make_old(&app, id).await;
            walk(&app, id, &editor, &author, &mut wrong).await;
        }
        repo::posts::delete(&app.db.write, id).await.unwrap();
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Every post route the routers register: `(method, route, body)`. The
/// list must equal them, so a new route fails `the_walk_covers_every_post_route`.
const POST_ROUTES: &[(&str, &str, &str)] = &[
    ("GET", "/admin/posts/{id}/edit", ""),
    (
        "POST",
        "/admin/posts/{id}",
        "title=Edited&content_json=%7B%22type%22%3A%22doc%22%2C%22content%22%3A%5B%5D%7D&action=save",
    ),
    ("POST", "/admin/posts/{id}/cover", "media_id="),
    ("GET", "/admin/posts/{id}/revisions", ""),
    ("GET", "/admin/posts/{id}/stats", ""),
    (
        "POST",
        "/admin/posts/{id}/revisions/{revision_id}/restore",
        "",
    ),
    ("POST", "/admin/posts/{id}/preview", ""),
    ("POST", "/admin/posts/{id}/trash", ""),
    ("POST", "/admin/posts/{id}/restore", ""),
    ("GET", "/admin/posts/{id}/purge", ""),
    ("POST", "/admin/posts/{id}/purge", ""),
    ("GET", "/admin/posts/{id}/html", ""),
    (
        "POST",
        "/admin/posts/{id}/html",
        "title=Map&slug=map&summary=&tags=&display_mode=embedded&action=save",
    ),
    ("POST", "/admin/posts/{id}/html/versions", ""),
    (
        "POST",
        "/admin/posts/{id}/html/versions/{version}/current",
        "",
    ),
    (
        "POST",
        "/api/v1/posts/{id}/autosave",
        r#"{"title":"Auto","content_json":{"type":"doc","content":[]}}"#,
    ),
];

#[test]
fn the_walk_covers_every_post_route() {
    let listed: std::collections::BTreeSet<(String, String)> = POST_ROUTES
        .iter()
        .map(|(m, r, _)| (m.to_string(), r.to_string()))
        .collect();
    let registered: std::collections::BTreeSet<(String, String)> =
        common::routes::registered_routes()
            .into_iter()
            .filter(|(_, r)| is_route_of_one_post(r))
            .collect();
    assert_eq!(listed, registered);
}

/// A route under `/admin/posts/{…}` or `/api/v1/posts/{…}`, whatever the
/// parameter is called.
fn is_route_of_one_post(route: &str) -> bool {
    ["/admin/posts/", "/api/v1/posts/"].iter().any(|prefix| {
        route
            .strip_prefix(prefix)
            .and_then(|rest| rest.split('/').next())
            .is_some_and(|segment| segment.starts_with('{') && segment.ends_with('}'))
    })
}

#[test]
fn the_filter_sees_any_parameter_name() {
    assert!(is_route_of_one_post("/admin/posts/{id}"));
    assert!(is_route_of_one_post("/admin/posts/{post_id}/cover"));
    assert!(is_route_of_one_post("/api/v1/posts/{post}/autosave"));
    assert!(!is_route_of_one_post("/admin/posts/new"));
    assert!(!is_route_of_one_post("/admin/posts"));
    assert!(!is_route_of_one_post("/api/v1/posts"));
}

/// Every route of post `id`, as an editor and as an author: all `404`.
async fn walk(app: &TestApp, id: i64, editor: &str, author: &str, wrong: &mut Vec<String>) {
    let routes: Vec<(&str, String, &str)> = POST_ROUTES
        .iter()
        .map(|(method, route, body)| {
            // The post is the first parameter; any other one is `1`.
            let mut first = true;
            let path = route
                .split('/')
                .map(|segment| {
                    if !segment.starts_with('{') {
                        segment.to_string()
                    } else if std::mem::take(&mut first) {
                        id.to_string()
                    } else {
                        "1".to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            (*method, path, *body)
        })
        .collect();
    for (who, cookie) in [("editor", editor), ("author", author)] {
        for (method, path, body) in &routes {
            let got = status(app, method, path, cookie, body).await;
            if got != StatusCode::NOT_FOUND.as_u16() {
                wrong.push(format!("{who} {method} {path}: {got}"));
            }
        }
    }
}

#[tokio::test]
async fn saving_keeps_the_slug_null() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let id = about_post(&app, "text", false).await;
    posts::save(&app.db, &admin, id, &draft("About me", None, &[]))
        .await
        .unwrap();
    posts::save(
        &app.db,
        &admin,
        id,
        &draft("About me", Some("typed-slug"), &[]),
    )
    .await
    .unwrap();
    let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
    assert_eq!(post.slug, None);
    assert_eq!(post.title, "About me");
}

#[tokio::test]
async fn publishes_without_slug() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let id = about_post(&app, "text", false).await;
    posts::save(&app.db, &admin, id, &draft("About me", None, &[]))
        .await
        .unwrap();
    posts::publish(&app.db, &admin, id).await.unwrap();
    let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
    assert_eq!((post.status.as_str(), post.slug), ("published", None));

    repo::about::set_placement(&app.db.write, id, "about_old")
        .await
        .unwrap();
    let empty = about_post(&app, "text", false).await;
    repo::posts::set_meta(&app.db.write, empty, "", "", None)
        .await
        .unwrap();
    assert!(matches!(
        posts::publish(&app.db, &admin, empty).await,
        Err(ServiceError::InvalidInput("error.post_title_required"))
    ));
}

#[tokio::test]
async fn schedule_trash_cover_tags_fullscreen_refused() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let id = about_post(&app, "text", false).await;
    let now = jiff::Timestamp::now();
    let later = now + std::time::Duration::from_secs(3600);
    assert!(matches!(
        posts::schedule(&app.db, &admin, id, later, now).await,
        Err(ServiceError::Conflict("about_page"))
    ));
    assert!(matches!(
        posts::trash(&app.db, &admin, id).await,
        Err(ServiceError::Conflict("about_page"))
    ));
    assert!(matches!(
        posts::set_cover(&app.db, &admin, id, Some(1)).await,
        Err(ServiceError::Conflict("about_page"))
    ));
    // A save drops tags and cover without failing.
    posts::save(
        &app.db,
        &admin,
        id,
        &draft("About me", None, &["one", "two"]),
    )
    .await
    .unwrap();
    let tags = repo::tags::for_post(&app.db.read, id).await.unwrap();
    assert!(tags.is_empty());
    let image = {
        let mut conn = app.db.write.acquire().await.unwrap();
        repo::media::insert_or_get(
            &mut conn,
            &repo::media::NewMedia {
                sha256: "abc",
                path: "ab/abc.png",
                mime: "image/png",
                size_bytes: 10,
                width: 1,
                height: 1,
                original_name: "a.png",
                uploaded_by: Some(admin.id),
                clean: true,
            },
        )
        .await
        .unwrap()
    };
    let with_cover = Draft {
        cover_media_id: Some(image),
        ..draft("About me", None, &["one", "two"])
    };
    posts::save(&app.db, &admin, id, &with_cover).await.unwrap();
    let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
    assert_eq!((post.deleted_at, post.cover_media_id), (None, None));

    repo::about::set_placement(&app.db.write, id, "about_old")
        .await
        .unwrap();
    let html = about_post(&app, "html", false).await;
    let parts = app.state.html_parts();
    assert!(matches!(
        html_posts::set_display_mode(&parts, &admin, html, DisplayMode::Fullscreen).await,
        Err(ServiceError::Conflict("about_page"))
    ));
    let meta = HtmlMeta {
        title: "About me",
        summary: "",
        slug: Some("typed"),
        tags: &["one"],
        mode: DisplayMode::Fullscreen,
    };
    assert!(matches!(
        html_posts::save_meta(&parts, &admin, html, &meta).await,
        Err(ServiceError::Conflict("about_page"))
    ));
    let meta = HtmlMeta {
        mode: DisplayMode::Embedded,
        ..meta
    };
    html_posts::save_meta(&parts, &admin, html, &meta)
        .await
        .unwrap();
    let post = repo::posts::find(&app.db.read, html)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(post.slug, None);
    assert!(
        repo::tags::for_post(&app.db.read, html)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn restored_old_page_is_a_normal_draft() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    signed_in_as(&app, "editor").await;
    let editor = user(&app, "editor@example.com").await;
    let dir = data_dir(&app);
    let id = about_post(&app, "text", true).await;
    make_old(&app, id).await;

    assert!(matches!(
        posts::restore(&app.db, &editor, id).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        posts::purge(&app.db, &dir.join("pages"), &dir.join("media"), &editor, id).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        posts::get_for_edit(&app.db, &editor, id).await,
        Err(ServiceError::NotFound)
    ));

    posts::restore(&app.db, &admin, id).await.unwrap();
    let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
    assert_eq!(post.placement, "post");
    assert_eq!(post.status, "draft");
    assert_eq!(post.deleted_at, None);
    posts::get_for_edit(&app.db, &editor, id).await.unwrap();
}

/// A form for an action the About page refuses (from a tab opened before
/// the post became the page) gets a 409 that says so and leads to
/// Blog › About, in both languages.
#[tokio::test]
async fn a_refused_action_says_it_is_the_about_page() {
    let app = app_with(&[]).await;
    let id = about_post(&app, "text", false).await;
    let cookie = signed_in(&app).await;
    for (lang, expected) in [
        ("en", "This is now the About page"),
        ("vi", "Đây là trang Giới thiệu"),
    ] {
        let (status, _, body) = post_form_from(
            &app,
            "localhost",
            &format!("/admin/posts/{id}/trash"),
            &cookie,
            &format!("_csrf={CSRF}"),
            &[("accept-language", lang.as_bytes())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains(expected), "{lang}: {body}");
        assert!(body.contains(r#"href="/admin/blog/about""#), "{body}");
    }
    let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
    assert_eq!(post.deleted_at, None);
}
