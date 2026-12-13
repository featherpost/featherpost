//! The editor page and its form actions (save, publish, schedule, …).
mod common;

use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;
use serde_json::{Value, json};

const HOST: &str = "localhost";
const EDITOR_CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

async fn author(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

fn doc(text: &str) -> Value {
    json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
}

/// A draft with a title and a one-paragraph body.
async fn draft(app: &TestApp, user: &User, title: &str, text: &str) -> i64 {
    let id = posts::create(&app.db, user).await.unwrap();
    let content = doc(text).to_string();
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

/// A urlencoded editor form with the CSRF field.
fn form(fields: &[(&str, &str)]) -> String {
    let mut pairs: Vec<(&str, &str)> = vec![("_csrf", CSRF)];
    pairs.extend_from_slice(fields);
    serde_urlencoded::to_string(&pairs).unwrap()
}

async fn submit(app: &TestApp, cookie: &str, path: &str, body: &str) -> Reply {
    post_form_from(app, HOST, path, cookie, body, &[], None).await
}

async fn page(app: &TestApp, cookie: &str, path: &str) -> Reply {
    let reply = get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    reply
}

/// The JSON embedded in `<script type="application/json" id="post-data">`.
fn post_data(body: &str) -> Value {
    let start = body.find("id=\"post-data\">").expect("post-data element") + 15;
    let end = start + body[start..].find("</script>").unwrap();
    serde_json::from_str(&body[start..end]).expect("post-data is JSON")
}

async fn manual_revisions(app: &TestApp, id: i64) -> Vec<posts::RevisionSummary> {
    posts::revisions(&app.db, &admin_reader(), id)
        .await
        .unwrap()
        .into_iter()
        .filter(|r| !r.is_autosave)
        .collect()
}

async fn post_count(app: &TestApp) -> i64 {
    posts::list_admin(
        &app.db,
        &admin_reader(),
        posts::AdminFilter::All,
        posts::AuthorFilter::Any,
        1,
        50,
    )
    .await
    .unwrap()
    .total
}

#[tokio::test]
async fn new_editor_creates_nothing() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, "/admin/posts/new").await.2;
    assert!(body.contains("data-post-id=\"\""));
    assert!(body.contains("action=\"/admin/posts\""));
    assert!(post_data(&body)["id"].is_null());
    assert_eq!(post_count(&app).await, 0);
}

#[tokio::test]
async fn edit_page_embeds_post_data() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài đầu tiên", "xin chào").await;
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/edit"))
        .await
        .2;
    assert!(body.contains("id=\"post-data\""));
    assert!(body.contains(&format!("action=\"/admin/posts/{id}\"")));
    assert!(body.contains("editor.js"));
    assert!(body.contains("editor.css"));
    let data = post_data(&body);
    assert_eq!(data["id"], id);
    assert_eq!(data["title"], "Bài đầu tiên");
    assert_eq!(data["content"], doc("xin chào"));
    assert_eq!(data["status"], "draft");
    assert_eq!(data["api_base"], "/api/v1");
    assert_eq!(data["csrf"], CSRF);
    assert!(data["autosave"].is_null());
    // The current revision: the editor clears its local copy only once a
    // newer one exists.
    let current = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap()
        .post
        .current_revision_id;
    assert_eq!(data["revision_id"], json!(current));
    // RFC 3339, compared with the copy the browser may keep.
    assert!(
        data["revision_at"]
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .is_ok()
    );
    assert!(
        data["i18n"]
            .as_object()
            .unwrap()
            .keys()
            .all(|k| k.starts_with("editor."))
    );
    assert!(!data["i18n"].as_object().unwrap().is_empty());
}

#[tokio::test]
async fn editor_page_escapes_embedded_json() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let nasty = "</script><script>alert(1)</script><!-- {{x}}";
    let id = draft(&app, &user, nasty, nasty).await;
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/edit"))
        .await
        .2;
    assert!(!body.contains("</script><script>alert(1)"));
    let script = body.split("id=\"post-data\">").nth(1).unwrap();
    let script = script.split("</script>").next().unwrap();
    assert!(!script.contains("<!--"));
    let data = post_data(&body);
    assert_eq!(data["title"], nasty);
    assert_eq!(data["content"], doc(nasty));
}

#[tokio::test]
async fn editor_csp_allows_inline_styles_only_here() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    for path in [
        "/admin/posts/new".to_string(),
        format!("/admin/posts/{id}/edit"),
        // The revision preview shows the same content as the editor.
        format!("/admin/posts/{id}/revisions"),
    ] {
        let csp = page(&app, &cookie, &path).await.1["content-security-policy"].clone();
        assert_eq!(
            csp,
            format!("{EDITOR_CSP}; script-src http://localhost/admin/assets/"),
            "{path}"
        );
        assert!(!csp.contains('\n'), "one CSP header only: {csp}");
    }
    for path in ["/admin/posts", "/admin", "/admin/settings"] {
        let csp = page(&app, &cookie, path).await.1["content-security-policy"].clone();
        assert_eq!(
            csp,
            "default-src 'self'; frame-ancestors 'none'; base-uri 'self'; \
             script-src http://localhost/admin/assets/",
            "{path}"
        );
    }
}

#[tokio::test]
async fn form_save_creates_revision() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "one").await;
    let before = manual_revisions(&app, id).await.len();
    let content = doc("two").to_string();
    let body = form(&[
        ("title", "T2"),
        ("summary", "S"),
        ("slug", ""),
        ("tags", "rust, web"),
        ("content_json", &content),
        ("action", "save"),
    ]);
    let reply = submit(&app, &cookie, &format!("/admin/posts/{id}"), &body).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts/{id}/edit?saved=draft")
    );
    assert_eq!(manual_revisions(&app, id).await.len(), before + 1);
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.post.title, "T2");
    assert_eq!(ed.revision.body_text, "two");
    assert_eq!(ed.tags.len(), 2);

    let body = page(&app, &cookie, &reply.1["location"]).await.2;
    assert!(body.contains("Changes saved.") || body.contains("Đã lưu thay đổi."));
}

#[tokio::test]
async fn form_publish_saves_then_publishes() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Old", "old text").await;
    let content = doc("new text").to_string();
    let body = form(&[
        ("title", "Ready"),
        ("content_json", &content),
        ("action", "publish"),
    ]);
    let reply = submit(&app, &cookie, &format!("/admin/posts/{id}"), &body).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts/{id}/edit?saved=published")
    );
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.post.status, "published");
    assert_eq!(ed.revision.body_text, "new text");
    assert_eq!(ed.post.title, "Ready");
    // The slug derived from the first title stays.
    assert_eq!(ed.post.slug.as_deref(), Some("old"));

    // A published post's primary button updates it.
    let body = page(&app, &cookie, &reply.1["location"]).await.2;
    assert!(body.contains("Update") || body.contains("Cập nhật"));
}

#[tokio::test]
async fn form_schedule_needs_time() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Later", "x").await;
    let content = doc("x").to_string();
    let path = format!("/admin/posts/{id}");

    for at in ["", "tomorrow"] {
        let body = form(&[
            ("title", "Later"),
            ("content_json", &content),
            ("action", "schedule"),
            ("publish_at", at),
        ]);
        let reply = submit(&app, &cookie, &path, &body).await;
        assert_eq!(reply.0, 422, "{at:?}");
        assert!(
            reply.2.contains("Choose a date and time.") || reply.2.contains("Chọn ngày và giờ."),
            "{at:?}"
        );
    }
    let body = form(&[
        ("title", "Later"),
        ("content_json", &content),
        ("action", "schedule"),
    ]);
    assert_eq!(submit(&app, &cookie, &path, &body).await.0, 422);

    // Far in the future so the handler's own clock never matters.
    let at = "2099-01-01T00:00:00Z".to_string();
    let body = form(&[
        ("title", "Later"),
        ("content_json", &content),
        ("action", "schedule"),
        ("publish_at", &at),
    ]);
    let reply = submit(&app, &cookie, &path, &body).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts/{id}/edit?saved=scheduled")
    );
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.post.status, "scheduled");

    let body = form(&[
        ("title", "Later"),
        ("content_json", &content),
        ("action", "unschedule"),
    ]);
    let reply = submit(&app, &cookie, &path, &body).await;
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts/{id}/edit?saved=unscheduled")
    );
    let reply = submit(&app, &cookie, &path, &body).await;
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts/{id}/edit?notice=not_scheduled")
    );
}

#[tokio::test]
async fn form_errors_keep_input() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let content = doc("x").to_string();
    let body = form(&[
        ("title", "Tiêu đề đã gõ"),
        ("slug", "Bad Slug"),
        ("content_json", &content),
        ("action", "save"),
    ]);
    let reply = submit(&app, &cookie, &format!("/admin/posts/{id}"), &body).await;
    assert_eq!(reply.0, 422);
    assert!(reply.2.contains("Tiêu đề đã gõ"));
    assert!(reply.2.contains("value=\"Bad Slug\""));
    assert!(reply.2.contains("id=\"slug-error\""));
    assert!(
        reply.2.contains("lowercase letters") || reply.2.contains("chữ thường"),
        "{}",
        reply.2
    );
    let csp = &reply.1["content-security-policy"];
    assert!(csp.contains("'unsafe-inline'"));
    // Nothing was saved.
    assert_eq!(
        posts::get_for_edit(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .post
            .title,
        "T"
    );

    // A taken slug is shown next to the slug field too.
    let other = draft(&app, &user, "Other", "x").await;
    let body = form(&[
        ("title", "Other"),
        ("slug", "t"),
        ("content_json", &content),
        ("action", "save"),
    ]);
    let reply = submit(&app, &cookie, &format!("/admin/posts/{other}"), &body).await;
    assert_eq!(reply.0, 422);
    assert!(reply.2.contains("id=\"slug-error\""));
}

#[tokio::test]
async fn double_publish_redirects_with_notice() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Twice", "x").await;
    let content = doc("x").to_string();
    let body = form(&[
        ("title", "Twice"),
        ("content_json", &content),
        ("action", "publish"),
    ]);
    let path = format!("/admin/posts/{id}");
    assert_eq!(submit(&app, &cookie, &path, &body).await.0, 303);
    let reply = submit(&app, &cookie, &path, &body).await;
    assert_eq!(reply.0, 303);
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts/{id}/edit?notice=already_published")
    );
    let body = page(&app, &cookie, &reply.1["location"]).await.2;
    assert!(body.contains("class=\"notice\""));
}

#[tokio::test]
async fn stale_tab_save_keeps_history() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "start").await;
    let before = manual_revisions(&app, id).await.len();
    let path = format!("/admin/posts/{id}");
    for text in ["version A", "version B", "version A"] {
        let content = doc(text).to_string();
        let body = form(&[
            ("title", text),
            ("content_json", &content),
            ("action", "save"),
        ]);
        assert_eq!(submit(&app, &cookie, &path, &body).await.0, 303);
    }
    let revs = manual_revisions(&app, id).await;
    assert_eq!(revs.len(), before + 3);
    assert!(revs.iter().any(|r| r.title == "version B"));
}

#[tokio::test]
async fn create_via_form() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = submit(
        &app,
        &cookie,
        "/admin/posts",
        &form(&[("title", "Từ biểu mẫu"), ("action", "save")]),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let location = &reply.1["location"];
    let id: i64 = location
        .strip_prefix("/admin/posts/")
        .and_then(|rest| rest.strip_suffix("/edit?saved=draft"))
        .unwrap_or_else(|| panic!("unexpected {location}"))
        .parse()
        .unwrap();
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.post.title, "Từ biểu mẫu");
    assert_eq!(post_count(&app).await, 1);
}

#[tokio::test]
async fn forms_need_csrf() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    let body = "title=X&action=save";
    for path in ["/admin/posts".to_string(), format!("/admin/posts/{id}")] {
        let reply = submit(&app, &cookie, &path, body).await;
        assert_eq!(reply.0, 403, "{path}");
    }
    assert_eq!(post_count(&app).await, 1);
}

#[tokio::test]
async fn trashed_post_is_read_only() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Gone", "x").await;
    posts::trash(&app.db, &user, id).await.unwrap();
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/edit"))
        .await
        .2;
    assert!(
        body.contains("This post is in the Trash") || body.contains("Bài này đang ở Thùng rác")
    );
    assert!(body.contains(&format!("action=\"/admin/posts/{id}/restore\"")));
    assert!(body.contains("<fieldset class=\"editor-fields\" disabled>"));
    assert_eq!(post_data(&body)["read_only"], true);
}

#[tokio::test]
async fn unknown_post_is_404() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = get_with(
        &app,
        HOST,
        "/admin/posts/999/edit",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 404);
}

#[tokio::test]
async fn long_posts_fit_in_the_form() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Long", "x").await;
    // About 200 KB of JSON, well over the 64 KB of other admin forms.
    let text = "Một đoạn văn khá dài. ".repeat(8000);
    let content = doc(&text).to_string();
    let body = form(&[
        ("title", "Long"),
        ("content_json", &content),
        ("action", "save"),
    ]);
    let reply = submit(&app, &cookie, &format!("/admin/posts/{id}"), &body).await;
    assert_eq!(reply.0, 303, "{}", &reply.2[..reply.2.len().min(200)]);
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.revision.body_text, text.trim_end());
}

/// The header buttons and the label of the button that saves without
/// changing the status.
fn save_button(body: &str) -> Option<&str> {
    let at = body.find("class=\"button save-button\"")?;
    let tag = &body[at..];
    Some(&tag[..tag.find("</button>").unwrap()])
}

#[tokio::test]
async fn save_button_label_follows_status() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let en = [
        ("cookie", cookie.as_bytes()),
        ("accept-language", b"en".as_slice()),
    ];

    let new = get_with(&app, HOST, "/admin/posts/new", &en).await.2;
    assert!(save_button(&new).unwrap().contains("Save draft"));

    let id = draft(&app, &user, "S", "x").await;
    let path = format!("/admin/posts/{id}/edit");
    let body = get_with(&app, HOST, &path, &en).await.2;
    assert!(save_button(&body).unwrap().contains("Save draft"));
    // Every header button has an accessible name for its icon-only form.
    assert!(body.contains("class=\"button preview-button\" type=\"submit\" form=\"preview-form\" aria-label=\"Preview\""));
    assert!(
        save_button(&body)
            .unwrap()
            .contains("aria-label=\"Save draft\"")
    );

    let now: jiff::Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    let at = now + jiff::SignedDuration::from_hours(24);
    posts::schedule(&app.db, &user, id, at, now).await.unwrap();
    let body = get_with(&app, HOST, &path, &en).await.2;
    let button = save_button(&body).unwrap();
    assert!(button.contains("Save changes") && !button.contains("Save draft"));

    let vi = [
        ("cookie", cookie.as_bytes()),
        ("accept-language", b"vi".as_slice()),
    ];
    let body = get_with(&app, HOST, &path, &vi).await.2;
    assert!(save_button(&body).unwrap().contains("Lưu thay đổi"));

    // A published post saves with its primary "Update" button.
    posts::publish(&app.db, &user, id).await.unwrap();
    let body = get_with(&app, HOST, &path, &en).await.2;
    assert!(save_button(&body).is_none());
}

/// Save `title`/`text` as a new manual revision of an existing post.
async fn resave(app: &TestApp, user: &User, id: i64, title: &str, text: &str) {
    let content = doc(text).to_string();
    let d = Draft {
        title,
        summary: "",
        slug: None,
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&app.db, user, id, &d).await.unwrap();
}

#[tokio::test]
async fn revisions_page_lists_and_previews() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Tiêu đề một", "nội dung đầu").await;
    resave(&app, &user, id, "Tiêu đề hai", "nội dung sau").await;
    let revs = manual_revisions(&app, id).await;
    let (newest, first) = (revs[0].id, revs[1].id);

    let body = page(&app, &cookie, &format!("/admin/posts/{id}/revisions"))
        .await
        .2;
    assert!(body.contains("Tiêu đề một") && body.contains("Tiêu đề hai"));
    assert!(body.contains("class=\"revision-preview\""));
    // Default: the current revision, so no restore button.
    assert!(body.contains("nội dung sau") && !body.contains("nội dung đầu"));
    assert!(!body.contains("/restore\""));
    assert!(body.contains("data-format=\"datetime\""));

    let body = page(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/revisions?rev={first}"),
    )
    .await
    .2;
    assert!(body.contains("nội dung đầu") && !body.contains("nội dung sau"));
    assert!(body.contains(&format!(
        "action=\"/admin/posts/{id}/revisions/{first}/restore\""
    )));
    assert!(!body.contains(&format!("revisions/{newest}/restore")));
}

#[tokio::test]
async fn revisions_preview_is_sanitised_html() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = posts::create(&app.db, &user).await.unwrap();
    let content = json!({"type": "doc", "content": [{"type": "paragraph", "content": [
        {"type": "text", "text": "bấm vào đây", "marks": [
            {"type": "link", "attrs": {"href": "javascript:x"}}]}
    ]}]})
    .to_string();
    let d = Draft {
        title: "Link",
        summary: "",
        slug: None,
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&app.db, &user, id, &d).await.unwrap();
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/revisions"))
        .await
        .2;
    assert!(body.contains("bấm vào đây"));
    assert!(!body.contains("javascript:"));
}

#[tokio::test]
async fn restore_from_page() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Cũ", "bản cũ").await;
    resave(&app, &user, id, "Mới", "bản mới").await;
    let old = manual_revisions(&app, id).await[1].id;

    let reply = submit(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/revisions/{old}/restore"),
        &form(&[]),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts/{id}/edit?saved=restored")
    );
    let editable = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert!(editable.revision.content_json.contains("bản cũ"));
    assert_eq!(editable.revision.title, "Cũ");

    let body = page(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/edit?saved=restored"),
    )
    .await
    .2;
    assert!(body.contains("Version restored."));
}

#[tokio::test]
async fn restore_foreign_revision_404() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let a = draft(&app, &user, "A", "a").await;
    let b = draft(&app, &user, "B", "b").await;
    let foreign = manual_revisions(&app, b).await[0].id;
    let reply = submit(
        &app,
        &cookie,
        &format!("/admin/posts/{a}/revisions/{foreign}/restore"),
        &form(&[]),
    )
    .await;
    assert_eq!(reply.0, 404);
    let reply = get_with(
        &app,
        HOST,
        &format!("/admin/posts/{a}/revisions?rev={foreign}"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 404);
}

#[tokio::test]
async fn oversized_content_says_too_large() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Big", "x").await;
    // Over the 2 MiB document limit, under the form limit.
    let content = doc(&"a".repeat(2 * 1024 * 1024 + 256 * 1024)).to_string();
    let body = form(&[
        ("title", "Big"),
        ("content_json", &content),
        ("action", "save"),
    ]);
    let reply = submit(&app, &cookie, &format!("/admin/posts/{id}"), &body).await;
    assert_eq!(reply.0, 422);
    let at = reply.2.find("id=\"content-error\"").expect("content error");
    let message = &reply.2[at..at + 200];
    assert!(
        message.contains("too large") || message.contains("quá lớn"),
        "{message}"
    );
    assert!(!message.contains("could not be read") && !message.contains("Không đọc được"));
}

#[tokio::test]
async fn expired_session_submit_drops_stale_saved_notice() {
    let app = app_with(&[]).await;
    // A form posted after the session ended, from a page whose address
    // still says an earlier save worked.
    let reply = post_form_from(
        &app,
        HOST,
        "/admin/posts/5",
        "",
        &form(&[("title", "T"), ("action", "save")]),
        &[(
            "referer",
            b"http://localhost/admin/posts/5/edit?saved=draft&x=1&notice=already_published",
        )],
        None,
    )
    .await;
    assert_eq!(reply.0, 303);
    assert_eq!(
        reply.1["location"],
        "/admin/login?next=%2Fadmin%2Fposts%2F5%2Fedit%3Fx%3D1"
    );
    let reply = post_form_from(
        &app,
        HOST,
        "/admin/posts/5",
        "",
        &form(&[("title", "T"), ("action", "save")]),
        &[(
            "referer",
            b"http://localhost/admin/posts/5/edit?saved=draft",
        )],
        None,
    )
    .await;
    assert_eq!(
        reply.1["location"],
        "/admin/login?next=%2Fadmin%2Fposts%2F5%2Fedit"
    );
}

#[tokio::test]
async fn create_with_invalid_input_stores_nothing() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let content = doc("typed before the first save").to_string();
    let body = form(&[
        ("title", "Tiêu đề mới"),
        ("slug", "Bad Slug"),
        ("content_json", &content),
        ("action", "save"),
    ]);
    let reply = submit(&app, &cookie, "/admin/posts", &body).await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert!(reply.2.contains("id=\"slug-error\""));
    assert!(reply.2.contains("value=\"Bad Slug\""));
    // The form posts to create again, and the typed text comes back.
    assert!(reply.2.contains("action=\"/admin/posts\""));
    assert_eq!(
        post_data(&reply.2)["content"],
        doc("typed before the first save")
    );
    assert_eq!(post_count(&app).await, 0);

    // A slug another post uses: also nothing stored.
    let user = author(&app).await;
    draft(&app, &user, "Taken", "x").await;
    let body = form(&[
        ("title", "Again"),
        ("slug", "taken"),
        ("content_json", &content),
        ("action", "save"),
    ]);
    let reply = submit(&app, &cookie, "/admin/posts", &body).await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert!(reply.2.contains("id=\"slug-error\""));
    assert_eq!(post_count(&app).await, 1);
}

#[tokio::test]
async fn create_publish_or_schedule_without_title_stores_nothing() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let content = doc("no title yet").to_string();
    let future = "2099-01-01T00:00:00Z";
    for fields in [
        vec![("action", "publish")],
        vec![("action", "schedule"), ("publish_at", future)],
    ] {
        let mut all = vec![("title", "  "), ("content_json", content.as_str())];
        all.extend(fields);
        let reply = submit(&app, &cookie, "/admin/posts", &form(&all)).await;
        assert_eq!(reply.0, 422, "{}", reply.2);
        assert!(reply.2.contains("id=\"title-error\""), "{}", reply.2);
        // The form posts to create again, with the typed text.
        assert!(reply.2.contains("action=\"/admin/posts\""));
        assert_eq!(post_data(&reply.2)["content"], doc("no title yet"));
        assert_eq!(post_count(&app).await, 0);
    }
}

#[tokio::test]
async fn create_schedule_in_the_past_stores_nothing() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let content = doc("x").to_string();
    let body = form(&[
        ("title", "Late"),
        ("content_json", &content),
        ("action", "schedule"),
        ("publish_at", "2001-01-01T08:00:00Z"),
    ]);
    let reply = submit(&app, &cookie, "/admin/posts", &body).await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert_eq!(post_count(&app).await, 0);
}

#[tokio::test]
async fn document_is_embedded_once() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "only in post-data").await;
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/edit"))
        .await
        .2;
    // editor.js fills the field on submit; the document is only in post-data.
    assert!(
        body.contains(r#"<input type="hidden" name="content_json" value="">"#),
        "{body}"
    );
    assert_eq!(body.matches("only in post-data").count(), 1);
    assert_eq!(post_data(&body)["content"], doc("only in post-data"));

    // Without JavaScript the field is sent empty: the text is kept.
    let reply = submit(
        &app,
        &cookie,
        &format!("/admin/posts/{id}"),
        &form(&[
            ("title", "New title"),
            ("content_json", ""),
            ("action", "save"),
        ]),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.post.title, "New title");
    assert_eq!(
        serde_json::from_str::<Value>(&ed.revision.content_json).unwrap(),
        doc("only in post-data")
    );

    // With JavaScript the field carries the editor's document.
    let content = doc("from the editor").to_string();
    let reply = submit(
        &app,
        &cookie,
        &format!("/admin/posts/{id}"),
        &form(&[
            ("title", "New title"),
            ("content_json", &content),
            ("action", "save"),
        ]),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&ed.revision.content_json).unwrap(),
        doc("from the editor")
    );
}

#[tokio::test]
async fn settings_are_an_aside_and_a_new_post_has_its_action_forms() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, "/admin/posts/new").await.2;
    // Settings are not a <dialog> in the page (settings.js adds one on
    // phones only); the image dialog is the page's only one.
    assert!(body.contains(r#"<aside id="post-settings" class="post-settings""#));
    assert_eq!(body.matches("<dialog").count(), 1);
    assert!(body.contains("<dialog id=\"image-dialog\""));
    assert!(!body.contains("role=\"complementary\""));
    // editor.js points these at the post once it is created.
    assert!(body.contains(r#"<form id="preview-form" method="post" target="_blank" hidden>"#));
    assert!(body.contains(r#"<form id="trash-form" method="post" hidden>"#));
    assert!(body.contains(r#"form="preview-form" aria-label="Preview" disabled>"#));
    assert!(body.contains(r#"form="trash-form" hidden>"#));
}

#[tokio::test]
async fn revisions_default_to_the_current_revision_not_the_autosave() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Đã lưu", "bản đã lưu").await;
    posts::autosave(
        &app.db,
        &user,
        id,
        "Chưa lưu",
        &doc("bản tự lưu").to_string(),
    )
    .await
    .unwrap();
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/revisions"))
        .await
        .2;
    // The autosave is listed, but the preview shows the current revision.
    assert!(body.contains("Chưa lưu"));
    assert!(
        body.contains("bản đã lưu") && !body.contains("bản tự lưu"),
        "{body}"
    );
    assert!(!body.contains("/restore\""));
}

#[tokio::test]
async fn revisions_of_a_trashed_post_cannot_be_restored() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Cũ", "bản cũ").await;
    resave(&app, &user, id, "Mới", "bản mới").await;
    let old = manual_revisions(&app, id).await[1].id;
    posts::trash(&app.db, &user, id).await.unwrap();
    let body = page(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/revisions?rev={old}"),
    )
    .await
    .2;
    assert!(body.contains("This post is in the Trash."), "{body}");
    assert!(
        !body.contains(&format!("revisions/{old}/restore")),
        "{body}"
    );
}

#[tokio::test]
async fn revisions_rev_parameter() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Một", "bản một").await;
    resave(&app, &user, id, "Hai", "bản hai").await;
    // Not a number: the default (the current revision).
    let body = page(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/revisions?rev=abc"),
    )
    .await
    .2;
    assert!(body.contains("bản hai") && !body.contains("bản một"));
    // A number no revision of this post has: 404.
    let reply = get_with(
        &app,
        HOST,
        &format!("/admin/posts/{id}/revisions?rev=999999"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 404);
}

#[tokio::test]
async fn restoring_the_current_revision_changes_nothing() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Một", "bản một").await;
    let before = manual_revisions(&app, id).await;
    let current = before[0].id;
    let reply = submit(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/revisions/{current}/restore"),
        &form(&[]),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        format!("/admin/posts/{id}/edit?notice=already_current")
    );
    assert_eq!(manual_revisions(&app, id).await.len(), before.len());
    let body = page(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/edit?notice=already_current"),
    )
    .await
    .2;
    assert!(
        body.contains("This version is already the current one."),
        "{body}"
    );
}

#[tokio::test]
async fn an_unreadable_revision_says_so() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Một", "bản một").await;
    let broken = repo::revisions::insert(
        &app.db.write,
        &repo::revisions::NewRevision {
            post_id: id,
            title: "Broken",
            content_json: "not a document",
            body_html: "",
            body_text: "",
            fonts_used: "[]",
            word_count: 0,
            outline_json: "[]",
            author_id: user.id,
        },
    )
    .await
    .unwrap();
    let body = page(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/revisions?rev={broken}"),
    )
    .await
    .2;
    assert!(
        body.contains("This version could not be displayed."),
        "{body}"
    );
}

#[tokio::test]
async fn revision_select_options_show_utc_and_the_current_marker() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Một", "bản một").await;
    let rev = &manual_revisions(&app, id).await[0];
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/revisions"))
        .await
        .2;
    let minute = rev.created_at[..16].replace('T', " ");
    assert!(
        body.contains(&format!(
            r#"data-datetime="{}" data-rest=" · Saved · Một (current)">{minute} UTC · Saved · Một (current)</option>"#,
            rev.created_at
        )),
        "{body}"
    );
}

#[tokio::test]
async fn editor_page_has_the_image_picker() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "T", "x").await;
    for path in [
        "/admin/posts/new".to_string(),
        format!("/admin/posts/{id}/edit"),
    ] {
        let body = page(&app, &cookie, &path).await.2;
        assert!(body.contains("<dialog id=\"image-dialog\""), "{path}");
        assert!(body.contains("data-media-api=\"/api/v1/media\""), "{path}");
        assert!(body.contains("id=\"image-tab-library\""), "{path}");
        assert!(body.contains("id=\"image-tab-link\""), "{path}");
        assert!(body.contains("id=\"image-search\""), "{path}");
        assert!(
            body.contains("accept=\"image/png,image/jpeg,image/gif,image/webp\""),
            "{path}"
        );
        assert!(body.contains("id=\"editor-hint\""), "{path}");
    }
    // The strings editor.js shows come with the page.
    let body = page(&app, &cookie, "/admin/posts/new").await.2;
    let data = post_data(&body);
    for key in [
        "editor.media_uploading",
        "editor.media_upload_failed",
        "editor.media_empty",
        "editor.media_load_more",
    ] {
        assert!(data["i18n"][key].is_string(), "{key}");
    }
}

/// The names listed in the editor's `data-fonts` attribute.
fn editor_fonts(body: &str) -> Vec<String> {
    let rest = body.split("data-fonts=\"").nth(1).expect("data-fonts");
    let raw = rest.split('"').next().unwrap();
    let json = raw.replace("&quot;", "\"").replace("&#x27;", "'");
    serde_json::from_str(&json).expect("data-fonts is a JSON list")
}

#[tokio::test]
async fn editor_lists_the_catalog_and_links_the_blog_stylesheet() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Bài", "xin chào").await;
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/edit"))
        .await
        .2;
    let names = editor_fonts(&body);
    let catalog: Vec<String> = featherpost::render::fonts::CATALOG
        .iter()
        .map(|f| f.name.to_string())
        .collect();
    assert_eq!(names.len(), 10);
    assert_eq!(names, catalog);
    assert!(body.contains("href=\"/fonts/fonts.css?v="));
}

#[tokio::test]
async fn pre_m12_font_pick_still_renders_as_a_class() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let user = author(&app).await;
    let id = posts::create(&app.db, &user).await.unwrap();
    let content = json!({"type": "doc", "content": [{"type": "paragraph", "content": [
        {"type": "text", "text": "chữ Lora", "marks": [
            {"type": "textStyle", "attrs": {"fontFamily": "Lora"}}
        ]}
    ]}]})
    .to_string();
    let d = Draft {
        title: "Cũ",
        summary: "",
        slug: Some("cu"),
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&app.db, &user, id, &d).await.unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    let (status, _, body) = get(&app, HOST, "/posts/cu").await;
    assert_eq!(status, 200);
    assert!(body.contains("class=\"font-lora\""), "{body}");
}
