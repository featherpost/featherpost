//! The admin post list: tabs, search, paging, escaping and language.
mod common;

use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

const HOST: &str = "localhost";

async fn author(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

/// A draft with a title and a one-paragraph body.
async fn draft(app: &TestApp, user: &User, title: &str) -> i64 {
    let id = posts::create(&app.db, user).await.unwrap();
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "body"}]}
    ]})
    .to_string();
    let d = Draft {
        title,
        summary: "",
        slug: None,
        content_json: &content,
        tags: &["rust"],
        cover_media_id: None,
    };
    posts::save(&app.db, user, id, &d).await.unwrap();
    id
}

async fn list(app: &TestApp, cookie: &str, query: &str, extra: &[(&str, &[u8])]) -> Reply {
    let mut headers: Vec<(&str, &[u8])> = extra.to_vec();
    headers.push(("cookie", cookie.as_bytes()));
    let reply = get_with(app, HOST, &format!("/admin/posts{query}"), &headers).await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    reply
}

#[tokio::test]
async fn list_requires_session() {
    let app = app_with(&[]).await;
    let reply = get(&app, HOST, "/admin/posts").await;
    assert_eq!(reply.0, 303);
    assert_eq!(reply.1["location"], "/admin/login?next=%2Fadmin%2Fposts");
}

#[tokio::test]
async fn list_tabs_filter() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    draft(&app, &user, "Bản nháp một").await;
    let live = draft(&app, &user, "Bài đã đăng").await;
    posts::publish(&app.db, &user, live).await.unwrap();
    let trashed = draft(&app, &user, "Bài đã xóa").await;
    posts::trash(&app.db, &user, trashed).await.unwrap();

    let body = list(&app, &cookie, "?status=draft", &[]).await.2;
    assert!(body.contains("Bản nháp một"));
    assert!(!body.contains("Bài đã đăng"));
    assert!(!body.contains("Bài đã xóa"));

    let body = list(&app, &cookie, "?status=trash", &[]).await.2;
    assert!(body.contains("Bài đã xóa"));
    assert!(!body.contains("Bản nháp một"));
    assert!(body.contains(&format!("/admin/posts/{trashed}/purge")));

    let body = list(&app, &cookie, "?status=published", &[]).await.2;
    assert!(body.contains("Bài đã đăng"));
    assert!(!body.contains("Bản nháp một"));
    assert!(body.contains("target=\"_blank\""));

    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(body.contains("Bản nháp một") && body.contains("Bài đã đăng"));
    assert!(!body.contains("Bài đã xóa"));
    assert!(body.contains("rust"));

    let body = list(&app, &cookie, "?status=nonsense", &[]).await.2;
    assert!(body.contains("Bài đã đăng") && !body.contains("Bài đã xóa"));
}

#[tokio::test]
async fn list_marks_only_the_active_tab() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = list(&app, &cookie, "?status=trash", &[]).await.2;
    let tabs = body.split("class=\"tabs\"").nth(1).unwrap();
    let tabs = tabs.split("</nav>").next().unwrap();
    assert_eq!(tabs.matches("aria-current=\"page\"").count(), 1);
    let at = tabs.find("aria-current=\"page\"").unwrap();
    assert!(tabs[at..].contains("Thùng rác") || tabs[at..].contains("Trash"));
}

#[tokio::test]
async fn list_search_by_title() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    draft(&app, &user, "Đường về nhà").await;
    draft(&app, &user, "Chuyện khác").await;
    let trashed = draft(&app, &user, "Đường đã xóa").await;
    posts::trash(&app.db, &user, trashed).await.unwrap();
    let body = list(&app, &cookie, "?q=duong", &[]).await.2;
    assert!(body.contains("Đường về nhà"));
    assert!(!body.contains("Chuyện khác"));
    assert!(!body.contains("Đường đã xóa"));
    // q is ignored outside the All tab.
    let body = list(&app, &cookie, "?status=draft&q=duong", &[]).await.2;
    assert!(body.contains("Chuyện khác"));
}

#[tokio::test]
async fn list_paginates() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    for i in 0..21 {
        draft(&app, &user, &format!("Bài số {i:02}")).await;
    }
    let body = list(&app, &cookie, "", &[]).await.2;
    assert_eq!(body.matches("class=\"post-title\"").count(), 20);
    assert!(body.contains("page=2"));
    let body = list(&app, &cookie, "?page=2", &[]).await.2;
    assert_eq!(body.matches("class=\"post-title\"").count(), 1);
    assert!(body.contains("rel=\"prev\""));
}

#[tokio::test]
async fn list_escapes_titles() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    draft(&app, &user, "<img src=x onerror=1>").await;
    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(!body.contains("<img src=x"));
    assert!(body.contains("&lt;img src=x onerror=1&gt;"));
}

#[tokio::test]
async fn list_is_bilingual() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let en = list(&app, &cookie, "", &[("accept-language", b"en")])
        .await
        .2;
    assert!(en.contains("Write a post"));
    let vi = list(&app, &cookie, "", &[("accept-language", b"vi")])
        .await
        .2;
    assert!(vi.contains("Viết bài mới"));
}

#[tokio::test]
async fn list_view_link_uses_public_host_in_split_mode() {
    let app = split_app().await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Xin chào").await;
    posts::publish(&app.db, &user, id).await.unwrap();
    let reply = get_with(
        &app,
        "admin.example.com",
        "/admin/posts?status=published",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    // The template escapes "/" in attribute values; browsers read it back.
    let html = reply.2.replace("&#x2f;", "/");
    assert!(html.contains("href=\"https://blog.example.com/posts/xin-chao\""));
}

/// A urlencoded form carrying only the CSRF field.
fn csrf_form() -> String {
    format!("_csrf={CSRF}")
}

async fn act(app: &TestApp, cookie: &str, path: &str, extra: &[(&str, &[u8])]) -> Reply {
    post_form_from(app, HOST, path, cookie, &csrf_form(), extra, None).await
}

#[tokio::test]
async fn trash_and_restore_from_list() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài sẽ xóa").await;

    let reply = act(&app, &cookie, &format!("/admin/posts/{id}/trash"), &[]).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts?notice=trashed&post={id}")
    );
    assert!(
        posts::get_for_edit(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .post
            .deleted_at
            .is_some()
    );

    // The notice offers Undo as a POST restore form.
    let body = list(&app, &cookie, &format!("?notice=trashed&post={id}"), &[])
        .await
        .2;
    assert!(body.contains(&format!("action=\"/admin/posts/{id}/restore\"")));
    assert!(body.contains("Hoàn tác") || body.contains("Undo"));
    // A non-numeric post id offers no Undo form.
    let body = list(&app, &cookie, "?notice=trashed&post=x%22%3E", &[])
        .await
        .2;
    assert!(!body.contains("/restore\""));

    // The Referer under /admin/posts is kept, with its query.
    let other = draft(&app, &user, "Bài khác").await;
    let referer = b"https://localhost/admin/posts?status=draft&page=2";
    let reply = act(
        &app,
        &cookie,
        &format!("/admin/posts/{other}/trash"),
        &[("referer", referer)],
    )
    .await;
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts?status=draft&page=2&notice=trashed&post={other}")
    );

    let reply = act(&app, &cookie, &format!("/admin/posts/{id}/restore"), &[]).await;
    assert_eq!(reply.0, 303);
    assert_eq!(
        reply.1["location"],
        "/admin/posts?status=trash&notice=restored"
    );
    assert!(
        posts::get_for_edit(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .post
            .deleted_at
            .is_none()
    );
    let body = list(&app, &cookie, "?status=trash&notice=restored", &[])
        .await
        .2;
    assert!(body.contains("class=\"notice"));
}

#[tokio::test]
async fn undo_returns_to_the_list_it_came_from() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Lỡ tay").await;
    act(&app, &cookie, &format!("/admin/posts/{id}/trash"), &[]).await;
    // Undo on the list the post was trashed from.
    let referer =
        format!("http://localhost/admin/posts?status=draft&page=2&notice=trashed&post={id}");
    let reply = act(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/restore"),
        &[("referer", referer.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 303);
    assert_eq!(
        reply.1["location"],
        "/admin/posts?status=draft&page=2&notice=restored"
    );
    // Restore from the trash tab stays there.
    act(&app, &cookie, &format!("/admin/posts/{id}/trash"), &[]).await;
    let reply = act(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/restore"),
        &[("referer", b"https://localhost/admin/posts?status=trash")],
    )
    .await;
    assert_eq!(
        reply.1["location"],
        "/admin/posts?status=trash&notice=restored"
    );
}

#[tokio::test]
async fn trash_redirect_ignores_foreign_referer() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    for referer in [
        &b"https://evil.example/"[..],
        b"https://evil.example/admin/posts",
        b"http://localhost/admin/settings",
        b"http://localhost/admin/postsx",
        b"http://localhost:8080/admin/posts?status=draft",
        b"http://localhost/admin/posts//evil.example",
        b"http://localhost/admin/posts/../settings",
    ] {
        let id = draft(&app, &user, "Bài").await;
        let reply = act(
            &app,
            &cookie,
            &format!("/admin/posts/{id}/trash"),
            &[("referer", referer)],
        )
        .await;
        assert_eq!(reply.0, 303);
        assert_eq!(
            reply.1["location"],
            format!("/admin/posts?notice=trashed&post={id}"),
            "{}",
            String::from_utf8_lossy(referer)
        );
    }
}

#[tokio::test]
async fn purge_needs_confirmation_page_then_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài <b>xóa</b> hẳn").await;
    posts::trash(&app.db, &user, id).await.unwrap();

    let path = format!("/admin/posts/{id}/purge");
    let en = get_with(
        &app,
        HOST,
        &path,
        &[("cookie", cookie.as_bytes()), ("accept-language", b"en")],
    )
    .await;
    assert_eq!(en.0, 200, "{}", en.2);
    assert!(en.2.contains("Delete forever?"));
    assert!(
        en.2.replace("&#x2f;", "/")
            .contains("&lt;b&gt;xóa&lt;/b&gt;")
    );
    assert!(!en.2.contains("<b>xóa</b>"));
    assert!(en.2.contains("This cannot be undone."));
    assert!(en.2.contains("status=trash"));
    assert!(en.2.contains("method=\"post\""));
    let vi = get_with(
        &app,
        HOST,
        &path,
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert!(vi.2.contains("Xóa vĩnh viễn?"));
    assert!(vi.2.contains("Không thể hoàn tác."));

    // Still there after the GET.
    assert!(
        posts::get_for_edit(&app.db, &admin_reader(), id)
            .await
            .is_ok()
    );
    let reply = act(&app, &cookie, &path, &[]).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/posts?status=trash&notice=purged"
    );
    assert!(
        posts::get_for_edit(&app.db, &admin_reader(), id)
            .await
            .is_err()
    );
    let body = list(&app, &cookie, "?status=trash&notice=purged", &[])
        .await
        .2;
    assert!(body.contains("class=\"notice"));
}

#[tokio::test]
async fn purge_live_post_is_404_on_get_and_redirects_on_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài còn sống").await;
    let path = format!("/admin/posts/{id}/purge");

    let reply = get_with(&app, HOST, &path, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(reply.0, 404);
    let reply = act(&app, &cookie, &path, &[]).await;
    assert_eq!(reply.0, 303);
    assert_eq!(reply.1["location"], "/admin/posts?notice=not_in_trash");
    assert!(
        posts::get_for_edit(&app.db, &admin_reader(), id)
            .await
            .is_ok()
    );

    // Restoring a live post and trashing a trashed one conflict the same way.
    let reply = act(&app, &cookie, &format!("/admin/posts/{id}/restore"), &[]).await;
    assert_eq!(reply.0, 303);
    assert_eq!(reply.1["location"], "/admin/posts?notice=not_in_trash");
    posts::trash(&app.db, &user, id).await.unwrap();
    let reply = act(&app, &cookie, &format!("/admin/posts/{id}/trash"), &[]).await;
    assert_eq!(reply.0, 303);
    assert_eq!(reply.1["location"], "/admin/posts?notice=in_trash");
    let body = list(&app, &cookie, "?notice=in_trash", &[]).await.2;
    assert!(body.contains("class=\"notice"));

    // Unknown ids are 404 everywhere.
    let reply = get_with(
        &app,
        HOST,
        "/admin/posts/9999/purge",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 404);
    for action in ["trash", "restore", "purge"] {
        let reply = act(&app, &cookie, &format!("/admin/posts/9999/{action}"), &[]).await;
        assert_eq!(reply.0, 404, "{action}");
    }
}

#[tokio::test]
async fn trash_actions_need_csrf() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài").await;
    for action in ["trash", "restore", "purge"] {
        let reply = post_form_from(
            &app,
            HOST,
            &format!("/admin/posts/{id}/{action}"),
            &cookie,
            "_csrf=wrong",
            &[],
            None,
        )
        .await;
        assert_eq!(reply.0, 403, "{action}");
    }
    assert!(
        posts::get_for_edit(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .post
            .deleted_at
            .is_none()
    );
}

#[tokio::test]
async fn trash_from_editor_returns_to_list_with_undo() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài trong trình soạn").await;
    let referer = format!("https://{HOST}/admin/posts/{id}/edit");
    let reply = act(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/trash"),
        &[("referer", referer.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 303);
    let location = reply.1["location"].clone();
    assert_eq!(location, format!("/admin/posts?notice=trashed&post={id}"));
    let body = list(
        &app,
        &cookie,
        location.strip_prefix("/admin/posts").unwrap(),
        &[],
    )
    .await
    .2;
    assert!(body.contains("class=\"notice"));
    assert!(body.contains(&format!("action=\"/admin/posts/{id}/restore\"")));
}

#[tokio::test]
async fn list_clamps_page_past_the_end() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let mut ids = Vec::new();
    for i in 0..21 {
        ids.push(draft(&app, &user, &format!("Bài số {i:02}")).await);
    }
    // A page past the end shows the last page, not an empty list.
    let body = list(&app, &cookie, "?page=99", &[]).await.2;
    assert_eq!(body.matches("class=\"post-title\"").count(), 1);
    assert!(body.contains("21–21 / 21"), "range");
    assert!(body.contains("rel=\"prev\""));
    assert!(!body.contains("rel=\"next\""));

    // Trashing the only post on page 2 returns to page 2, which is now
    // past the end: page 1 with its 20 posts and the Undo notice.
    let on_last = ids[0];
    let reply = act(
        &app,
        &cookie,
        &format!("/admin/posts/{on_last}/trash"),
        &[("referer", b"https://localhost/admin/posts?page=2")],
    )
    .await;
    let location = reply.1["location"].clone();
    assert_eq!(
        location,
        format!("/admin/posts?page=2&notice=trashed&post={on_last}")
    );
    let body = list(&app, &cookie, &location["/admin/posts".len()..], &[])
        .await
        .2;
    assert_eq!(body.matches("class=\"post-title\"").count(), 20);
    assert!(body.contains("1–20 / 20"), "range");
    assert!(!body.contains("rel=\"next\""));
    assert!(body.contains(&format!("action=\"/admin/posts/{on_last}/restore\"")));
}

#[tokio::test]
async fn list_shows_each_tag_even_with_a_comma_in_its_name() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = posts::create(&app.db, &user).await.unwrap();
    let d = Draft {
        title: "Tagged",
        summary: "",
        slug: None,
        content_json: featherpost::render::doc::empty_doc(),
        tags: &["Rust, the language", "Go"],
        cover_media_id: None,
    };
    posts::save(&app.db, &user, id, &d).await.unwrap();
    let page = posts::list_admin(
        &app.db,
        &admin_reader(),
        posts::AdminFilter::All,
        posts::AuthorFilter::Any,
        1,
        20,
    )
    .await
    .unwrap();
    let names: Vec<_> = page.items[0].tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Go", "Rust, the language"]);
    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(
        body.contains(r#"<li class="tag">Go</li><li class="tag">Rust, the language</li>"#),
        "{body}"
    );
}

#[tokio::test]
async fn search_label_says_it_searches_posts() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let en = list(&app, &cookie, "", &[("accept-language", b"en")])
        .await
        .2;
    assert!(en.contains(r#"placeholder="Search posts""#), "{en}");
    let vi = list(&app, &cookie, "", &[("accept-language", b"vi")])
        .await
        .2;
    assert!(vi.contains(r#"placeholder="Tìm bài viết""#), "{vi}");
}

#[tokio::test]
async fn row_actions_are_icons_with_labels() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài có nút").await;
    posts::publish(&app.db, &user, id).await.unwrap();
    let body = list(&app, &cookie, "", &[]).await.2;
    for label in ["View", "Edit", "Move to trash"] {
        assert!(
            body.contains(&format!(r#"<span class="action-label">{label}</span>"#)),
            "{label}: {body}"
        );
    }
    assert!(body.matches(r#"class="icon-action"#).count() >= 3);
}

/// The account `signed_in_as(app, role)` created.
async fn member(app: &TestApp, role: &str) -> User {
    repo::users::find_by_username(&app.db.read, &format!("{role}@example.com"))
        .await
        .unwrap()
        .unwrap()
}

/// POST a form with the CSRF field as `cookie`.
async fn post_as(app: &TestApp, cookie: &str, path: &str, fields: &str) -> Reply {
    let body = if fields.is_empty() {
        format!("_csrf={CSRF}")
    } else {
        format!("_csrf={CSRF}&{fields}")
    };
    post_form_from(app, HOST, path, cookie, &body, &[], None).await
}

#[tokio::test]
async fn author_sees_only_own_posts() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "author").await;
    let admin = author(&app).await;
    let me = member(&app, "author").await;
    draft(&app, &admin, "Zebracorn của quản trị").await;
    let trashed = draft(&app, &admin, "Zebracorn bỏ đi").await;
    posts::trash(&app.db, &admin, trashed).await.unwrap();
    draft(&app, &me, "Zebracorn của tôi").await;

    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(body.contains("Zebracorn của tôi"), "{body}");
    assert!(!body.contains("Zebracorn của quản trị"), "{body}");
    // Another author's filter is ignored: still only mine.
    let body = list(&app, &cookie, &format!("?author={}", admin.id), &[])
        .await
        .2;
    assert!(body.contains("Zebracorn của tôi"), "{body}");
    assert!(!body.contains("Zebracorn của quản trị"), "{body}");
    // Search and the trash are filtered too.
    let body = list(&app, &cookie, "?q=zebracorn", &[]).await.2;
    assert!(body.contains("Zebracorn của tôi"), "{body}");
    assert!(!body.contains("Zebracorn của quản trị"), "{body}");
    let body = list(&app, &cookie, "?status=trash", &[]).await.2;
    assert!(!body.contains("Zebracorn bỏ đi"), "{body}");

    // The service forces `Mine` for an author.
    let page = posts::list_admin(
        &app.db,
        &me,
        posts::AdminFilter::All,
        posts::AuthorFilter::Any,
        1,
        50,
    )
    .await
    .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].author_name, "author");
}

#[tokio::test]
async fn editor_filters_the_list_by_author() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "editor").await;
    let admin = author(&app).await;
    let me = member(&app, "editor").await;
    draft(&app, &admin, "Bài của quản trị").await;
    draft(&app, &me, "Bài của biên tập").await;
    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(body.contains("Bài của quản trị") && body.contains("Bài của biên tập"));
    let body = list(&app, &cookie, "?author=mine", &[]).await.2;
    assert!(body.contains("Bài của biên tập") && !body.contains("Bài của quản trị"));
    let body = list(&app, &cookie, &format!("?author={}", admin.id), &[])
        .await
        .2;
    assert!(body.contains("Bài của quản trị") && !body.contains("Bài của biên tập"));
}

#[tokio::test]
async fn unknown_author_filter_shows_everybody() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "editor").await;
    let admin = author(&app).await;
    let me = member(&app, "editor").await;
    draft(&app, &admin, "Bài của quản trị").await;
    draft(&app, &me, "Bài của biên tập").await;
    // No such account: the list and the filter agree on "everybody", and
    // the stale value is not carried on by the tabs or the search.
    let body = list(
        &app,
        &cookie,
        "?author=99999",
        &[("accept-language", b"vi")],
    )
    .await
    .2;
    assert!(
        body.contains("Bài của quản trị") && body.contains("Bài của biên tập"),
        "{body}"
    );
    assert!(
        body.contains("<option value=\"\" selected>Mọi tác giả</option>"),
        "{body}"
    );
    assert!(!body.contains("99999"), "{body}");
}

#[tokio::test]
async fn author_cannot_open_or_change_others_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "author").await;
    let admin = author(&app).await;
    let id = draft(&app, &admin, "Không phải của bạn").await;
    let gone = draft(&app, &admin, "Trong thùng rác").await;
    posts::trash(&app.db, &admin, gone).await.unwrap();

    for path in [
        format!("/admin/posts/{id}/edit"),
        format!("/admin/posts/{id}/revisions"),
        format!("/admin/posts/{gone}/purge"),
    ] {
        let reply = get_with(&app, HOST, &path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(reply.0, 404, "GET {path}");
    }
    for (path, fields) in [
        (format!("/admin/posts/{id}"), "title=Mine&action=save"),
        (format!("/admin/posts/{id}"), "title=Mine&action=publish"),
        (format!("/admin/posts/{id}/trash"), ""),
        (format!("/admin/posts/{id}/preview"), ""),
        (format!("/admin/posts/{id}/cover"), "media_id="),
        (format!("/admin/posts/{gone}/restore"), ""),
        (format!("/admin/posts/{gone}/purge"), ""),
    ] {
        let reply = post_as(&app, &cookie, &path, fields).await;
        assert_eq!(reply.0, 404, "POST {path} {fields}: {}", reply.2);
    }
    let post = posts::get(&app.db, &admin, id).await.unwrap();
    assert_eq!(post.title, "Không phải của bạn");
    assert_eq!(post.status, "draft");
    assert!(post.deleted_at.is_none());
    assert!(
        posts::get(&app.db, &admin, gone)
            .await
            .unwrap()
            .deleted_at
            .is_some()
    );
    // The JSON autosave refuses it as well.
    let reply = api_post(
        &app,
        HOST,
        &format!("/api/v1/posts/{id}/autosave"),
        &cookie,
        r#"{"title":"x","content_json":{"type":"doc","content":[]}}"#,
    )
    .await;
    assert_eq!(reply.0, 404, "{}", reply.2);
}

#[tokio::test]
async fn author_edits_and_publishes_own_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "author").await;
    let me = member(&app, "author").await;
    let id = draft(&app, &me, "Bài của tôi").await;
    let reply = get_with(
        &app,
        HOST,
        &format!("/admin/posts/{id}/edit"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    let reply = post_as(
        &app,
        &cookie,
        &format!("/admin/posts/{id}"),
        "title=B%C3%A0i+m%E1%BB%9Bi&action=publish",
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let post = posts::get(&app.db, &me, id).await.unwrap();
    assert_eq!(post.status, "published");
    assert_eq!(post.title, "Bài mới");
}

#[tokio::test]
async fn author_restores_own_post_but_cannot_purge() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "author").await;
    let me = member(&app, "author").await;
    let id = draft(&app, &me, "Bài sẽ xoá").await;
    let reply = post_as(&app, &cookie, &format!("/admin/posts/{id}/trash"), "").await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let body = list(&app, &cookie, "?status=trash", &[]).await.2;
    assert!(body.contains("Bài sẽ xoá"), "{body}");
    let reply = post_as(&app, &cookie, &format!("/admin/posts/{id}/restore"), "").await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert!(
        posts::get(&app.db, &me, id)
            .await
            .unwrap()
            .deleted_at
            .is_none()
    );

    posts::trash(&app.db, &me, id).await.unwrap();
    let reply = get_with(
        &app,
        HOST,
        &format!("/admin/posts/{id}/purge"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 404);
    let reply = post_as(&app, &cookie, &format!("/admin/posts/{id}/purge"), "").await;
    assert_eq!(reply.0, 404, "{}", reply.2);
    assert!(
        posts::get(&app.db, &me, id)
            .await
            .unwrap()
            .deleted_at
            .is_some()
    );
}

#[tokio::test]
async fn editor_edits_and_purges_any_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "editor").await;
    let admin = author(&app).await;
    let editor = member(&app, "editor").await;
    let id = draft(&app, &admin, "Bài của quản trị").await;
    let reply = get_with(
        &app,
        HOST,
        &format!("/admin/posts/{id}/edit"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    let reply = post_as(
        &app,
        &cookie,
        &format!("/admin/posts/{id}"),
        "title=S%E1%BB%ADa&action=publish",
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        posts::get(&app.db, &editor, id).await.unwrap().status,
        "published"
    );
    let reply = post_as(&app, &cookie, &format!("/admin/posts/{id}/trash"), "").await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let reply = get_with(
        &app,
        HOST,
        &format!("/admin/posts/{id}/purge"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    let reply = post_as(&app, &cookie, &format!("/admin/posts/{id}/purge"), "").await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert!(matches!(
        posts::get(&app.db, &admin, id).await,
        Err(featherpost::services::ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn posts_list_shows_author_column_and_filter_for_editor() {
    let app = app_with(&[]).await;
    signed_in_as(&app, "author").await;
    let cookie = signed_in_as(&app, "editor").await;
    let admin = author(&app).await;
    let writer = member(&app, "author").await;
    draft(&app, &admin, "Bài của quản trị").await;
    draft(&app, &writer, "Bài của tác giả").await;
    repo::users::set_disabled(&app.db.write, writer.id, true)
        .await
        .unwrap();

    let body = list(&app, &cookie, "", &[("accept-language", b"vi")])
        .await
        .2;
    assert!(body.contains("<h1>Bài viết</h1>"), "{body}");
    assert!(body.contains(">Tác giả</th>"), "{body}");
    assert!(
        body.contains("<td class=\"cell-author\">Admin</td>"),
        "{body}"
    );
    assert!(
        body.contains("<td class=\"cell-author\">author</td>"),
        "{body}"
    );
    assert!(
        body.contains("<select id=\"author-filter\" name=\"author\""),
        "{body}"
    );
    assert!(
        body.contains("<option value=\"\" selected>Mọi tác giả</option>"),
        "{body}"
    );
    assert!(
        body.contains("<option value=\"mine\">Bài của tôi</option>"),
        "{body}"
    );
    assert!(
        body.contains(&format!("<option value=\"{}\">Admin</option>", admin.id)),
        "{body}"
    );
    assert!(
        body.contains(&format!(
            "<option value=\"{}\">author (đã khoá)</option>",
            writer.id
        )),
        "{body}"
    );
    // The filter is kept by the tabs, the search and the pager.
    let body = list(&app, &cookie, "?author=mine", &[("accept-language", b"vi")])
        .await
        .2;
    assert!(body.contains("<option value=\"mine\" selected>"), "{body}");
    assert!(body.contains("?status=trash&amp;author=mine\""), "{body}");
    assert!(
        body.contains("<input type=\"hidden\" name=\"author\" value=\"mine\">"),
        "{body}"
    );
    for i in 0..21 {
        draft(&app, &admin, &format!("Thêm {i}")).await;
    }
    let body = list(
        &app,
        &cookie,
        &format!("?author={}", admin.id),
        &[("accept-language", b"vi")],
    )
    .await
    .2;
    assert!(
        body.contains(&format!("?page=2&amp;author={}\"", admin.id)),
        "{body}"
    );
}

#[tokio::test]
async fn author_list_titled_mine_without_html_tab() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "author").await;
    let me = member(&app, "author").await;
    let gone = draft(&app, &me, "Bài của tôi").await;
    posts::trash(&app.db, &me, gone).await.unwrap();
    draft(&app, &me, "Bài còn lại").await;
    let body = list(&app, &cookie, "", &[("accept-language", b"vi")])
        .await
        .2;
    assert!(body.contains("<h1>Bài viết của tôi</h1>"), "{body}");
    assert!(!body.contains(">Tác giả</th>"), "{body}");
    assert!(!body.contains("cell-author"), "{body}");
    assert!(!body.contains("name=\"author\""), "{body}");
    assert!(!body.contains("Bài HTML"), "{body}");
    assert!(
        body.contains(
            "Xóa sẽ chuyển vào Thùng rác; chỉ Biên tập viên và Quản trị viên xóa vĩnh viễn được."
        ),
        "{body}"
    );
    // In the trash an author restores but cannot delete for ever.
    let body = list(
        &app,
        &cookie,
        "?status=trash",
        &[("accept-language", b"vi")],
    )
    .await
    .2;
    assert!(
        body.contains(&format!("/admin/posts/{gone}/restore")),
        "{body}"
    );
    assert!(
        !body.contains(&format!("/admin/posts/{gone}/purge")),
        "{body}"
    );
    // The English twin.
    let body = list(&app, &cookie, "", &[("accept-language", b"en")])
        .await
        .2;
    assert!(body.contains("<h1>My posts</h1>"), "{body}");
}

#[tokio::test]
async fn author_empty_trash_says_who_deletes_for_ever() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "author").await;
    let vi = [("accept-language", &b"vi"[..])];
    let body = list(&app, &cookie, "?status=trash", &vi).await.2;
    assert!(
        body.contains(
            "Bài bị xóa sẽ nằm ở đây cho tới khi Biên tập viên hoặc Quản trị viên xóa vĩnh viễn."
        ),
        "{body}"
    );
    assert!(!body.contains("cho tới khi bạn xóa vĩnh viễn"), "{body}");
    let en = [("accept-language", &b"en"[..])];
    let body = list(&app, &cookie, "?status=trash", &en).await.2;
    assert!(
        body.contains("until an Editor or Administrator deletes them"),
        "{body}"
    );
    // Those who can purge keep the original text.
    let admin = signed_in(&app).await;
    let body = list(&app, &admin, "?status=trash", &vi).await.2;
    assert!(body.contains("cho tới khi bạn xóa vĩnh viễn"), "{body}");
}

#[tokio::test]
async fn the_list_shows_views_of_published_posts() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let published = draft(&app, &user, "Được đọc").await;
    posts::publish(&app.db, &user, published).await.unwrap();
    let unpublished = draft(&app, &user, "Chưa đăng").await;
    let today = jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .date()
        .to_string();
    repo::views::add_post(&app.db.write, published, &today, 12)
        .await
        .unwrap();
    let (_, _, body) = list(&app, &cookie, "", &[("accept-language", b"vi")]).await;
    let body = body.replace("&#x2f;", "/");
    assert!(body.contains("Lượt xem</th>"), "{body}");
    let link = format!("href=\"/admin/posts/{published}/stats\"");
    let at = body.find(&link).expect("a stats link");
    assert!(
        body[at..].split("</a>").next().unwrap().contains(">12<"),
        "{body}"
    );
    assert!(!body.contains(&format!("/admin/posts/{unpublished}/stats")));
    assert!(
        body.contains("<td class=\"cell-views\"><span class=\"muted\">—</span></td>"),
        "{body}"
    );
}

#[tokio::test]
async fn posts_once_published_keep_their_stats_link_even_in_the_trash() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let unpublished = draft(&app, &user, "Gỡ xuống").await;
    posts::publish(&app.db, &user, unpublished).await.unwrap();
    posts::unpublish(&app.db, &user, unpublished).await.unwrap();
    let scheduled = draft(&app, &user, "Hẹn giờ").await;
    let later = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(48);
    posts::schedule(&app.db, &user, scheduled, later, jiff::Timestamp::now())
        .await
        .unwrap();
    let trashed = draft(&app, &user, "Bỏ").await;
    posts::publish(&app.db, &user, trashed).await.unwrap();
    posts::trash(&app.db, &user, trashed).await.unwrap();
    let (_, _, body) = list(&app, &cookie, "", &[("accept-language", b"vi")]).await;
    let body = body.replace("&#x2f;", "/");
    assert!(
        body.contains(&format!("/admin/posts/{unpublished}/stats")),
        "{body}"
    );
    assert!(
        !body.contains(&format!("/admin/posts/{scheduled}/stats")),
        "{body}"
    );
    let (_, _, body) = list(
        &app,
        &cookie,
        "?status=trash",
        &[("accept-language", b"vi")],
    )
    .await;
    // A post in the trash keeps its numbers.
    assert!(
        body.replace("&#x2f;", "/")
            .contains(&format!("/admin/posts/{trashed}/stats"))
    );
}

#[tokio::test]
async fn list_filters_by_tag() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    draft(&app, &user, "Bài về Rust").await;
    let other = posts::create(&app.db, &user).await.unwrap();
    let d = Draft {
        title: "Bài về SQLite",
        summary: "",
        slug: None,
        content_json: r#"{"type":"doc","content":[]}"#,
        tags: &["sqlite"],
        cover_media_id: None,
    };
    posts::save(&app.db, &user, other, &d).await.unwrap();

    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(body.contains("id=\"tag-filter\""), "{body}");
    assert!(body.contains("<option value=\"sqlite\">"));

    let body = list(&app, &cookie, "?tag=sqlite", &[]).await.2;
    assert!(body.contains("Bài về SQLite"));
    assert!(!body.contains("Bài về Rust"));
    assert!(body.contains("<option value=\"sqlite\" selected>"));
    // The tabs keep the tag.
    assert!(body.contains("posts?status=draft&amp;tag=sqlite\""));

    // An unknown tag lists everything.
    let body = list(&app, &cookie, "?tag=nope", &[]).await.2;
    assert!(body.contains("Bài về SQLite") && body.contains("Bài về Rust"));

    // Nothing matches: say so, with a way back to the whole tab.
    let body = list(&app, &cookie, "?status=published&tag=sqlite", &[])
        .await
        .2;
    assert!(body.contains("No post matches these filters."), "{body}");
    assert!(body.contains("Clear filters"), "{body}");
    assert!(!body.contains("No posts yet"), "{body}");
}

#[tokio::test]
async fn list_has_an_html_tab() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    draft(&app, &user, "Bài thường").await;
    let html = draft(&app, &user, "Trang tương tác").await;
    sqlx::query("UPDATE posts SET kind = 'html' WHERE id = ?")
        .bind(html)
        .execute(&app.db.write)
        .await
        .unwrap();

    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(body.contains("posts?status=html\""));
    let body = list(&app, &cookie, "?status=html", &[]).await.2;
    assert!(body.contains("Trang tương tác"));
    assert!(!body.contains("Bài thường"));
}
