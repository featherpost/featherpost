//! JSON API v1: draft creation and autosave.
mod common;

use axum::http::Method;
use common::*;
use featherpost::services::posts;
use serde_json::{Value, json};

const HOST: &str = "localhost";

fn doc(text: &str) -> Value {
    json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
}

fn body(title: &str, content: &Value) -> String {
    json!({"title": title, "content_json": content}).to_string()
}

fn json_of(reply: &Reply) -> Value {
    serde_json::from_str(&reply.2).unwrap_or(Value::Null)
}

fn code(reply: &Reply) -> String {
    json_of(reply)["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn create_returns_id_and_edit_url() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = api_post(&app, HOST, "/api/v1/posts", &cookie, "").await;
    assert_eq!(reply.0, 201, "{}", reply.2);
    assert_eq!(reply.1.get("api-version").map(String::as_str), Some("1"));
    let v = json_of(&reply);
    let id = v["id"].as_i64().unwrap();
    assert_eq!(v["edit_url"], format!("/admin/posts/{id}/edit"));
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.post.status, "draft");
    // The editor compares it with the page's after a form save.
    assert_eq!(v["revision_id"], json!(ed.post.current_revision_id));
}

#[tokio::test]
async fn autosave_returns_saved_at() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = json_of(&api_post(&app, HOST, "/api/v1/posts", &cookie, "").await)["id"]
        .as_i64()
        .unwrap();
    let before = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap()
        .post
        .current_revision_id;
    let path = format!("/api/v1/posts/{id}/autosave");
    let reply = api_post(&app, HOST, &path, &cookie, &body("T", &doc("hello"))).await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    assert_eq!(reply.1.get("api-version").map(String::as_str), Some("1"));
    let saved = json_of(&reply)["saved_at"].as_str().unwrap().to_string();
    assert!(
        saved.parse::<jiff::Timestamp>().is_ok(),
        "not RFC 3339: {saved}"
    );
    let ed = posts::get_for_edit(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(ed.autosave.unwrap().body_text, "hello");
    assert_eq!(ed.post.current_revision_id, before);
}

#[tokio::test]
async fn api_without_session_is_401_json() {
    let app = app_with(&[]).await;
    let reply = api_post(&app, HOST, "/api/v1/posts", "", "").await;
    assert_eq!(reply.0, 401);
    assert!(reply.1["content-type"].starts_with("application/json"));
    assert_eq!(code(&reply), "unauthenticated");
    assert!(!reply.1.contains_key("location"));
}

#[tokio::test]
async fn api_requires_csrf_header() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let origin = format!("https://{HOST}");
    for token in [None, Some("wrong")] {
        let mut headers: Vec<(&str, &[u8])> =
            vec![("cookie", cookie.as_bytes()), ("origin", origin.as_bytes())];
        if let Some(t) = token {
            headers.push(("x-csrf-token", t.as_bytes()));
        }
        let reply = send(
            &app,
            Method::POST,
            HOST,
            "/api/v1/posts",
            &headers,
            "",
            None,
        )
        .await;
        assert_eq!(reply.0, 403);
        assert_eq!(code(&reply), "csrf");
    }
    let reply = send(
        &app,
        Method::POST,
        HOST,
        "/api/v1/posts",
        &[
            ("cookie", cookie.as_bytes()),
            ("origin", b"http://evil.example"),
            ("x-csrf-token", CSRF.as_bytes()),
        ],
        "",
        None,
    )
    .await;
    assert_eq!(reply.0, 403);
    assert_eq!(code(&reply), "csrf");
    assert_eq!(reply.1.get("api-version").map(String::as_str), Some("1"));
}

#[tokio::test]
async fn autosave_rejects_oversized_body() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let big = "a".repeat(3 * 1024 * 1024 + 512 * 1024);
    let reply = api_post(&app, HOST, "/api/v1/posts/1/autosave", &cookie, &big).await;
    assert_eq!(reply.0, 413);
    assert_eq!(code(&reply), "too_large");
}

#[tokio::test]
async fn autosave_rejects_invalid_content() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = json_of(&api_post(&app, HOST, "/api/v1/posts", &cookie, "").await)["id"]
        .as_i64()
        .unwrap();
    let path = format!("/api/v1/posts/{id}/autosave");
    let mut deep = doc("x");
    for _ in 0..200 {
        deep = json!({"type": "blockquote", "content": [deep]});
    }
    let reply = api_post(&app, HOST, &path, &cookie, &body("T", &deep)).await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert_eq!(code(&reply), "invalid_content");

    let long = "t".repeat(201);
    let reply = api_post(&app, HOST, &path, &cookie, &body(&long, &doc("x"))).await;
    assert_eq!(reply.0, 422);
    assert_eq!(code(&reply), "invalid_input");
    assert!(
        json_of(&reply)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("200 characters")
    );

    for bad in ["{", r#"{"title": "x"}"#, r#"{"content_json": {}}"#] {
        let reply = api_post(&app, HOST, &path, &cookie, bad).await;
        assert_eq!(reply.0, 400, "{bad}");
        assert_eq!(code(&reply), "bad_request");
    }
}

#[tokio::test]
async fn autosave_unknown_or_trashed_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = api_post(
        &app,
        HOST,
        "/api/v1/posts/999/autosave",
        &cookie,
        &body("T", &doc("x")),
    )
    .await;
    assert_eq!(reply.0, 404);
    assert_eq!(code(&reply), "not_found");

    let id = json_of(&api_post(&app, HOST, "/api/v1/posts", &cookie, "").await)["id"]
        .as_i64()
        .unwrap();
    let user = featherpost::services::auth::current_user(
        &app.db,
        cookie
            .split("; ")
            .next()
            .unwrap()
            .split_once('=')
            .unwrap()
            .1,
    )
    .await
    .unwrap()
    .unwrap();
    posts::trash(&app.db, &user, id).await.unwrap();
    let path = format!("/api/v1/posts/{id}/autosave");
    let reply = api_post(&app, HOST, &path, &cookie, &body("T", &doc("x"))).await;
    assert_eq!(reply.0, 409);
    assert_eq!(code(&reply), "in_trash");
}

#[tokio::test]
async fn api_works_in_every_mode() {
    // split: admin host only.
    let app = split_app().await;
    let cookie = signed_in(&app).await;
    let reply = api_post(&app, "admin.example.com", "/api/v1/posts", &cookie, "").await;
    assert_eq!(reply.0, 201, "{}", reply.2);
    let reply = api_post(&app, "blog.example.com", "/api/v1/posts", &cookie, "").await;
    assert_eq!(reply.0, 404, "{}", reply.2);

    // single: the public host.
    let app = app_with(&[
        ("DEPLOY_MODE", "single"),
        ("PUBLIC_HOST", "blog.example.com"),
    ])
    .await;
    let cookie = signed_in(&app).await;
    let reply = api_post(&app, "blog.example.com", "/api/v1/posts", &cookie, "").await;
    assert_eq!(reply.0, 201, "{}", reply.2);

    // local.
    let app = app_with(&[("DEPLOY_MODE", "local")]).await;
    let cookie = signed_in(&app).await;
    let reply = api_post(&app, HOST, "/api/v1/posts", &cookie, "").await;
    assert_eq!(reply.0, 201, "{}", reply.2);
}

#[tokio::test]
async fn unknown_api_path_is_json_404() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = api_post(&app, HOST, "/api/v1/nope", &cookie, "").await;
    assert_eq!(reply.0, 404);
    assert_eq!(code(&reply), "not_found");
    assert_eq!(reply.1.get("api-version").map(String::as_str), Some("1"));
    let reply = get(&app, HOST, "/api/v1/nope").await;
    assert_eq!(reply.0, 404);
    assert_eq!(code(&reply), "not_found");
    // Admin routes are not swallowed.
    let reply = get(&app, HOST, "/admin/login").await;
    assert_eq!(reply.0, 200);
}

#[tokio::test]
async fn non_numeric_id_is_json_404() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = api_post(
        &app,
        HOST,
        "/api/v1/posts/abc/autosave",
        &cookie,
        &body("T", &doc("x")),
    )
    .await;
    assert_eq!(reply.0, 404);
    assert_eq!(code(&reply), "not_found");
}

#[tokio::test]
async fn body_limit_is_three_mib() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = json_of(&api_post(&app, HOST, "/api/v1/posts", &cookie, "").await)["id"]
        .as_i64()
        .unwrap();
    let path = format!("/api/v1/posts/{id}/autosave");
    // About 2.5 MiB of JSON: valid content plus whitespace padding.
    let mut text = body("T", &doc("x"));
    text.push_str(&" ".repeat(2 * 1024 * 1024 + 512 * 1024));
    let reply = api_post(&app, HOST, &path, &cookie, &text).await;
    assert_eq!(reply.0, 200, "{}", &reply.2[..reply.2.len().min(200)]);
}

#[tokio::test]
async fn autosave_oversized_document_is_too_large() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = json_of(&api_post(&app, HOST, "/api/v1/posts", &cookie, "").await)["id"]
        .as_i64()
        .unwrap();
    let path = format!("/api/v1/posts/{id}/autosave");
    // A document over 2 MiB in a body under 3 MiB.
    let big = doc(&"a".repeat(2 * 1024 * 1024 + 256 * 1024));
    let reply = api_post(&app, HOST, &path, &cookie, &body("T", &big)).await;
    assert_eq!(reply.0, 413, "{}", &reply.2[..reply.2.len().min(200)]);
    assert_eq!(code(&reply), "too_large");
    assert!(
        json_of(&reply)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("too large")
    );
}
