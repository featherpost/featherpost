//! Signed preview links: the admin action, the public page and its headers.
mod common;

use common::*;
use featherpost::repo;
use featherpost::security::preview::{PREVIEW_TTL_SECS, sign};
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

const HOST: &str = "localhost";
const ADMIN: &str = "admin.example.com";
const PUBLIC: &str = "blog.example.com";
const PREVIEW_CSP: &str = "default-src 'none'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; base-uri 'none'; form-action 'none'";

async fn author(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

fn doc(text: &str) -> String {
    serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
    .to_string()
}

/// A saved draft with `title` and a one-paragraph `body`.
async fn draft(app: &TestApp, user: &User, title: &str, body: &str) -> i64 {
    let id = posts::create(&app.db, user).await.unwrap();
    let content = doc(body);
    let d = Draft {
        title,
        summary: "",
        slug: None,
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&app.db, user, id, &d).await.unwrap();
    id
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn token(app: &TestApp, id: i64) -> String {
    sign(&app.state.preview_key, id, now() + 600)
}

/// POST the preview action with only the CSRF field.
async fn ask_preview(app: &TestApp, host: &str, cookie: &str, id: i64) -> Reply {
    post_form_from(
        app,
        host,
        &format!("/admin/posts/{id}/preview"),
        cookie,
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await
}

fn assert_preview_headers(reply: &Reply) {
    let h = &reply.1;
    assert_eq!(h["cache-control"], "no-store");
    assert_eq!(h["x-robots-tag"], "noindex, nofollow");
    assert_eq!(h["referrer-policy"], "no-referrer");
    assert_eq!(h["content-security-policy"], PREVIEW_CSP);
}

#[tokio::test]
async fn preview_shows_unsaved_autosave() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài đã lưu", "saved text").await;
    posts::publish(&app.db, &user, id).await.unwrap();
    posts::autosave(&app.db, &user, id, "Tiêu đề <mới>", &doc("unsaved words"))
        .await
        .unwrap();
    let before = posts::revisions(&app.db, &admin_reader(), id)
        .await
        .unwrap()
        .len();

    let reply = ask_preview(&app, HOST, &cookie, id).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let location = reply.1["location"].clone();
    assert!(location.starts_with("/preview/"), "{location}");

    let page = get(&app, HOST, &location).await;
    assert_eq!(page.0, 200, "{}", page.2);
    assert!(
        page.2
            .contains("<h1 class=\"post-title\">Tiêu đề &lt;mới&gt;</h1>"),
        "{}",
        page.2
    );
    assert!(page.2.contains("Preview, not published."), "{}", page.2);
    assert!(page.2.contains("<p>unsaved words</p>"), "{}", page.2);
    assert!(!page.2.contains("saved text"));
    assert!(
        page.2.contains("<style>:root{--accent:#15171c}</style>"),
        "the preview gets the theme options"
    );

    // Asking for a preview saves nothing.
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.revision.title, "Bài đã lưu");
    assert!(ed.autosave.is_some());
    assert_eq!(
        posts::revisions(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .len(),
        before
    );
}

#[tokio::test]
async fn preview_without_autosave_shows_current_revision() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bản nháp", "draft words").await;
    let page = get(&app, HOST, &format!("/preview/{}", token(&app, id))).await;
    assert_eq!(page.0, 200, "{}", page.2);
    assert!(page.2.contains("<h1 class=\"post-title\">Bản nháp</h1>"));
    assert!(page.2.contains("<p>draft words</p>"));
}

#[tokio::test]
async fn preview_headers() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let ok = get(&app, HOST, &format!("/preview/{}", token(&app, id))).await;
    assert_eq!(ok.0, 200, "{}", ok.2);
    assert_preview_headers(&ok);
    // A refused token is not cached or indexed either.
    let refused = get(&app, HOST, "/preview/nonsense").await;
    assert_eq!(refused.0, 404);
    assert_preview_headers(&refused);
}

#[tokio::test]
async fn bad_tokens_are_404_without_a_reason() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let good = token(&app, id);
    let mac = good.rsplit('.').next().unwrap();
    let expires = now() + 600;
    let expired = sign(&app.state.preview_key, id, now() - 1);
    let too_long = sign(&app.state.preview_key, id, now() + PREVIEW_TTL_SECS + 60);
    let other_key = sign(&[9; 32], id, expires);
    let missing_post = sign(&app.state.preview_key, id + 100, expires);
    let tampered = format!("{}.{expires}.{mac}", id + 1);
    for bad in [
        expired,
        too_long,
        other_key,
        missing_post,
        tampered,
        "garbage".to_string(),
    ] {
        let reply = get(&app, HOST, &format!("/preview/{bad}")).await;
        assert_eq!(reply.0, 404, "{bad}");
        assert_eq!(reply.2, "Not found", "{bad}");
    }
}

#[tokio::test]
async fn preview_only_on_public_host() {
    let app = split_app().await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "split words").await;
    let path = format!("/preview/{}", token(&app, id));
    let cookie = signed_in(&app).await;
    let on_admin = get_with(&app, ADMIN, &path, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(on_admin.0, 404);
    let on_public = get(&app, PUBLIC, &path).await;
    assert_eq!(on_public.0, 200, "{}", on_public.2);
    assert!(on_public.2.contains("split words"));
    assert_preview_headers(&on_public);
}

#[tokio::test]
async fn preview_of_trashed_post_is_404() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let path = format!("/preview/{}", token(&app, id));
    posts::trash(&app.db, &user, id).await.unwrap();
    let reply = get(&app, HOST, &path).await;
    assert_eq!(reply.0, 404);
    assert_eq!(reply.2, "Not found");
    // No new link for a trashed post either.
    assert_eq!(ask_preview(&app, HOST, &cookie, id).await.0, 404);
}

#[tokio::test]
async fn admin_preview_redirects_to_public_host() {
    let app = split_app().await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let reply = ask_preview(&app, ADMIN, &cookie, id).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let location = &reply.1["location"];
    let prefix = format!("https://{PUBLIC}/preview/");
    assert!(location.starts_with(&prefix), "{location}");
    let path = location.strip_prefix(&format!("https://{PUBLIC}")).unwrap();
    assert_eq!(get(&app, PUBLIC, path).await.0, 200);
}

#[tokio::test]
async fn editor_lets_its_form_reach_the_public_host_in_split_mode() {
    // The preview form's redirect goes to the public host; the editor's
    // `form-action` must allow it.
    let app = split_app().await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let reply = get_with(
        &app,
        ADMIN,
        &format!("/admin/posts/{id}/edit"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    let csp = &reply.1["content-security-policy"];
    assert!(
        csp.contains(&format!("form-action 'self' https://{PUBLIC}; script-src ")),
        "{csp}"
    );
}

#[tokio::test]
async fn preview_needs_session_and_csrf() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let path = format!("/admin/posts/{id}/preview");

    let no_session = post_form_from(
        &app,
        HOST,
        &path,
        &format!("fp_csrf={CSRF}"),
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await;
    assert_eq!(no_session.0, 303);
    assert!(
        no_session.1["location"].starts_with("/admin/login"),
        "{}",
        no_session.1["location"]
    );

    let no_csrf = post_form_from(&app, HOST, &path, &cookie, "", &[], None).await;
    assert_eq!(no_csrf.0, 403);
}

#[tokio::test]
async fn preview_uses_theme_and_localised_banner() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bản nháp", "draft words").await;
    let path = format!("/preview/{}", token(&app, id));

    let en = get(&app, HOST, &path).await;
    assert_eq!(en.0, 200, "{}", en.2);
    assert!(en.2.contains("Preview, not published."), "{}", en.2);

    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
    let vi = get(&app, HOST, &path).await;
    assert_eq!(vi.0, 200, "{}", vi.2);
    assert!(vi.2.contains("Bản xem trước, chưa đăng."), "{}", vi.2);
    assert!(vi.2.contains("<html lang=\"vi\">"), "{}", vi.2);
    assert!(vi.2.contains("/assets/default/"), "{}", vi.2);
    assert!(vi.2.contains("rel=\"stylesheet\""), "{}", vi.2);
    assert!(!vi.2.contains("<script"), "{}", vi.2);
}

#[tokio::test]
async fn preview_csp_allows_theme_assets() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let reply = get(&app, HOST, &format!("/preview/{}", token(&app, id))).await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    assert_eq!(
        reply.1["content-security-policy"],
        "default-src 'none'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; base-uri 'none'; form-action 'none'"
    );
}

#[tokio::test]
async fn preview_is_not_cached() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "first words").await;
    let path = format!("/preview/{}", token(&app, id));
    let first = get(&app, HOST, &path).await;
    assert!(first.2.contains("first words"), "{}", first.2);
    assert!(!first.1.contains_key("etag"));

    posts::autosave(&app.db, &user, id, "T", &doc("second words"))
        .await
        .unwrap();
    let second = get(&app, HOST, &path).await;
    assert!(second.2.contains("second words"), "{}", second.2);
    assert!(!second.2.contains("first words"));
}

#[tokio::test]
async fn preview_page_has_no_canonical_or_og_url() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let page = get(&app, HOST, &format!("/preview/{}", token(&app, id))).await;
    assert_eq!(page.0, 200, "{}", page.2);
    assert!(!page.2.contains(r#"rel="canonical""#), "{}", page.2);
    assert!(!page.2.contains("og:url"));
}
