//! The members screen (Thành viên) and the public invite and reset pages.

mod common;

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::security::permissions::Role;
use featherpost::services::accounts;

const HOST: &str = "localhost";
const VI: (&str, &[u8]) = ("accept-language", b"vi");
const DEAD: &str = "Lời mời không còn hiệu lực, hãy xin link mới";
const NEW_PASSWORD: &str = "a long new passphrase here";

/// GET as `cookie` (may be empty) in Vietnamese.
async fn get_as(app: &TestApp, path: &str, cookie: &str) -> Reply {
    let mut headers: Vec<(&str, &[u8])> = vec![VI];
    if !cookie.is_empty() {
        headers.push(("cookie", cookie.as_bytes()));
    }
    get_with(app, HOST, path, &headers).await
}

/// POST a form as `cookie` in Vietnamese; `_csrf` is added.
async fn post_as(app: &TestApp, path: &str, cookie: &str, body: &str) -> Reply {
    let body = format!("_csrf={CSRF}&{body}");
    post_form_from(app, HOST, path, cookie, &body, &[VI], None).await
}

/// A cookie header with only the CSRF cookie (a browser without a session).
fn csrf_only(app: &TestApp) -> String {
    format!("{}={CSRF}", csrf_name(app))
}

/// The token of the first `/admin/{kind}/…` link in `html`.
fn token_in(html: &str, kind: &str) -> String {
    let marker = format!("/admin/{kind}/");
    let start = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no link: {html}"))
        + marker.len();
    html[start..]
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect()
}

async fn admin_user(app: &TestApp) -> repo::users::User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn user_named(app: &TestApp, username: &str) -> repo::users::User {
    repo::users::find_by_username(&app.db.read, username)
        .await
        .unwrap()
        .unwrap()
}

fn accept_body(name: &str, username: &str, password: &str) -> String {
    format!(
        "display_name={}&username={username}&password={}&password_confirm={}",
        name.replace(' ', "+"),
        password.replace(' ', "+"),
        password.replace(' ', "+"),
    )
}

#[tokio::test]
async fn admin_invites_and_person_joins() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let (status, shown_headers, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "display_name=Lan+Anh&role=author",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(shown_headers["cache-control"], "no-store");
    assert!(page.contains("Đã tạo link mời cho Lan Anh"), "{page}");
    let token = token_in(&page, "invite");
    assert_eq!(token.len(), 64);

    let (status, headers, form) = get_as(&app, &format!("/admin/invite/{token}"), "").await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert!(form.contains(r#"value="Lan Anh""#), "{form}");
    assert_eq!(headers["referrer-policy"], "same-origin");
    assert_eq!(headers["cache-control"], "no-store");

    let (status, headers, body) = post_as(
        &app,
        &format!("/admin/invite/{token}"),
        &csrf_only(&app),
        &accept_body("Lan Anh", "lan", PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    assert_eq!(headers["location"], "/admin");
    assert_eq!(headers["referrer-policy"], "same-origin");
    let session = set_cookie(&headers, session_name(&app)).expect("session cookie");
    let cookie = format!("{session}; {}", csrf_only(&app));
    let (status, _, _) = get_as(&app, "/admin", &cookie).await;
    assert_eq!(status, StatusCode::OK);

    let (_, _, members) = get_as(&app, "/admin/users", &admin).await;
    assert!(members.contains("@lan"), "{members}");
    assert!(members.contains("Tác giả ·"), "{members}");
    assert!(
        members.contains("2 tài khoản · 0 lời mời đang chờ"),
        "{members}"
    );
}

#[tokio::test]
async fn accepting_ends_the_old_session_of_the_browser() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let actor = admin_user(&app).await;
    let link = accounts::invite(&app.db, &actor, "Lan", Role::Editor, jiff::Timestamp::now())
        .await
        .unwrap();
    let (status, _, body) = post_as(
        &app,
        &format!("/admin/invite/{}", link.token),
        &admin,
        &accept_body("Lan", "lan", PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    // The administrator's session in this browser is gone.
    let (status, headers, _) = get_as(&app, "/admin/users", &admin).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers["location"].starts_with("/admin/login"));
}

#[tokio::test]
async fn invite_form_errors_keep_the_typed_values() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let actor = admin_user(&app).await;
    let link = accounts::invite(&app.db, &actor, "Lan", Role::Author, jiff::Timestamp::now())
        .await
        .unwrap();
    let path = format!("/admin/invite/{}", link.token);
    let (status, _, body) = post_as(
        &app,
        &path,
        &csrf_only(&app),
        &accept_body("Lan Anh", "lan", "short"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains(r#"value="Lan Anh""#), "{body}");
    assert!(body.contains(r#"value="lan""#), "{body}");
    // The link still works.
    let (status, _, _) = get_as(&app, &path, "").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn dead_link_page_is_the_same() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let actor = admin_user(&app).await;
    let now = jiff::Timestamp::now();
    let used = accounts::invite(&app.db, &actor, "Used", Role::Author, now)
        .await
        .unwrap();
    accounts::accept_invite(
        &app.db,
        &used.token,
        "Used",
        "used",
        PASSWORD,
        PASSWORD,
        None,
        now,
    )
    .await
    .unwrap();
    let old = now - jiff::SignedDuration::from_hours(49);
    let expired = accounts::invite(&app.db, &actor, "Old", Role::Author, old)
        .await
        .unwrap();
    let revoked = accounts::invite(&app.db, &actor, "Gone", Role::Author, now)
        .await
        .unwrap();
    accounts::revoke_invite(&app.db, &actor, revoked.id, now)
        .await
        .unwrap();
    let unknown = "ab".repeat(32);

    let mut pages = Vec::new();
    for token in [
        unknown.as_str(),
        &used.token,
        &expired.token,
        &revoked.token,
    ] {
        let (status, headers, body) = get_as(&app, &format!("/admin/invite/{token}"), "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(headers["referrer-policy"], "same-origin");
        assert_eq!(headers["cache-control"], "no-store");
        assert!(body.contains(DEAD), "{body}");
        assert!(!body.contains(token));
        pages.push(body);
    }
    assert!(pages.windows(2).all(|w| w[0] == w[1]));
    // Posting to a dead link shows the same page.
    let (status, headers, body) = post_as(
        &app,
        &format!("/admin/invite/{}", expired.token),
        &csrf_only(&app),
        &accept_body("Old", "old", PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "same-origin");
    assert_eq!(body, pages[0]);
}

#[tokio::test]
async fn pending_invite_list_never_shows_link() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let (_, _, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "display_name=H%C3%A0&role=editor",
    )
    .await;
    let token = token_in(&page, "invite");
    let (status, _, members) = get_as(&app, "/admin/users", &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(members.contains("Lời mời đang chờ"), "{members}");
    assert!(members.contains("Hà · Biên tập viên"), "{members}");
    assert!(members.contains("chưa dùng"), "{members}");
    assert!(!members.contains("/admin/invite/"), "{members}");
    assert!(!members.contains(&token));
}

#[tokio::test]
async fn renew_and_revoke_invites() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let actor = admin_user(&app).await;
    let link = accounts::invite(&app.db, &actor, "Hà", Role::Author, jiff::Timestamp::now())
        .await
        .unwrap();
    let (status, headers, page) = post_as(
        &app,
        &format!("/admin/users/invites/{}/renew", link.id),
        &admin,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(headers["cache-control"], "no-store");
    let fresh = token_in(&page, "invite");
    assert_ne!(fresh, link.token);
    let (status, _, _) = get_as(&app, &format!("/admin/invite/{}", link.token), "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = get_as(&app, &format!("/admin/invite/{fresh}"), "").await;
    assert_eq!(status, StatusCode::OK);

    let pending = accounts::list(&app.db, &actor, jiff::Timestamp::now())
        .await
        .unwrap()
        .invites;
    let (status, headers, _) = post_as(
        &app,
        &format!("/admin/users/invites/{}/revoke", pending[0].id),
        &admin,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers["location"].starts_with("/admin/users"));
    let (status, _, _) = get_as(&app, &format!("/admin/invite/{fresh}"), "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn email_button_only_with_smtp() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let (_, _, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "display_name=Lan&role=author",
    )
    .await;
    assert!(page.contains("/admin/invite/"), "{page}");
    assert!(!page.contains("Gửi qua email"), "{page}");

    let app = app_with(&[
        ("SMTP_URL", "smtps://mail.example.com"),
        ("SMTP_FROM", "blog@example.com"),
    ])
    .await;
    let admin = signed_in(&app).await;
    let (_, _, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "display_name=Lan&role=author",
    )
    .await;
    assert!(page.contains("Gửi qua email"), "{page}");
    assert!(page.contains("Chia sẻ…"), "{page}");
}

#[tokio::test]
async fn editor_gets_404_on_users_pages() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let admin = admin_user(&app).await;
    for role in ["editor", "author"] {
        let cookie = signed_in_as(&app, role).await;
        for path in [
            "/admin/users",
            "/admin/users/invite",
            &format!("/admin/users/{}", admin.id),
        ] {
            let (status, _, _) = get_as(&app, path, &cookie).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{role} GET {path}");
        }
        for path in [
            "/admin/users/invite".to_string(),
            format!("/admin/users/{}/role", admin.id),
            format!("/admin/users/{}/lock", admin.id),
            format!("/admin/users/{}/reset-link", admin.id),
            "/admin/users/invites/1/renew".to_string(),
        ] {
            let (status, _, _) = post_as(&app, &path, &cookie, "display_name=X&role=admin").await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{role} POST {path}");
        }
    }
    let after = admin_user(&app).await;
    assert_eq!(after.role, "admin");
    assert!(after.disabled_at.is_none());
}

#[tokio::test]
async fn invite_page_rate_limited() {
    let app = app_with(&[]).await;
    let path = format!("/admin/invite/{}", "cd".repeat(32));
    let body = format!("_csrf={CSRF}&{}", accept_body("X", "xyz", PASSWORD));
    let peer: std::net::SocketAddr = "203.0.113.9:5000".parse().unwrap();
    for _ in 0..5 {
        let (status, _, _) = post_form_from(
            &app,
            HOST,
            &path,
            &csrf_only(&app),
            &body,
            &[VI],
            Some(peer),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _, page) = post_form_from(
        &app,
        HOST,
        &path,
        &csrf_only(&app),
        &body,
        &[VI],
        Some(peer),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(page.contains("Thử quá nhiều lần"), "{page}");
    // The reset page shares the limiter.
    let reset = format!("/admin/reset/{}", "cd".repeat(32));
    let (status, _, _) = post_form_from(
        &app,
        HOST,
        &reset,
        &csrf_only(&app),
        &body,
        &[VI],
        Some(peer),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // Another client is not locked.
    let other: std::net::SocketAddr = "198.51.100.4:5000".parse().unwrap();
    let (status, _, _) = post_form_from(
        &app,
        HOST,
        &path,
        &csrf_only(&app),
        &body,
        &[VI],
        Some(other),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A failed sign-in from the test client, under its own account name so
/// only the IP key of the limiter adds up.
async fn failed_login(app: &TestApp, i: usize) -> StatusCode {
    let body = format!("_csrf={CSRF}&username=nobody{i}%40example.com&password=wrong+one&next=");
    post_form_from(app, HOST, "/admin/login", &csrf_only(app), &body, &[], None)
        .await
        .0
}

#[tokio::test]
async fn accepting_an_invite_keeps_earlier_sign_in_failures() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let (_, _, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "display_name=Lan&role=author",
    )
    .await;
    let token = token_in(&page, "invite");
    for i in 0..3 {
        assert_eq!(failed_login(&app, i).await, StatusCode::OK);
    }
    let (status, _, body) = post_as(
        &app,
        &format!("/admin/invite/{token}"),
        &csrf_only(&app),
        &accept_body("Lan", "lan", PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    // The accept neither counted nor wiped the three failures: two more lock.
    for i in 3..5 {
        assert_eq!(failed_login(&app, i).await, StatusCode::OK);
    }
    assert_eq!(failed_login(&app, 5).await, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_password_reset_keeps_earlier_sign_in_failures() {
    let app = app_with(&[]).await;
    let _editor = signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    let target = user_named(&app, "editor@example.com").await;
    let path = format!("/admin/users/{}/reset-link", target.id);
    let (_, _, page) = post_as(&app, &path, &admin, "").await;
    let token = token_in(&page, "reset");
    for i in 0..3 {
        assert_eq!(failed_login(&app, i).await, StatusCode::OK);
    }
    let pw = NEW_PASSWORD.replace(' ', "+");
    let (status, _, done) = post_as(
        &app,
        &format!("/admin/reset/{token}"),
        &csrf_only(&app),
        &format!("password={pw}&password_confirm={pw}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    for i in 3..5 {
        assert_eq!(failed_login(&app, i).await, StatusCode::OK);
    }
    assert_eq!(failed_login(&app, 5).await, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_reset_after_an_expired_lock_does_not_lock_sign_in() {
    use std::time::{Duration, Instant};
    let app = app_with(&[]).await;
    let _editor = signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    let target = user_named(&app, "editor@example.com").await;
    let path = format!("/admin/users/{}/reset-link", target.id);
    let (_, _, page) = post_as(&app, &path, &admin, "").await;
    let token = token_in(&page, "reset");
    // Five failed sign-ins two minutes ago: their one-minute lock is over.
    let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
    let keys = [featherpost::security::rate_limit::ip_key(ip)];
    let then = Instant::now() - Duration::from_secs(120);
    for _ in 0..5 {
        app.state.limiter.fail(&keys, then);
    }
    let pw = NEW_PASSWORD.replace(' ', "+");
    let (status, _, done) = post_as(
        &app,
        &format!("/admin/reset/{token}"),
        &csrf_only(&app),
        &format!("password={pw}&password_confirm={pw}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    // The working reset added no lock: the sign-in form answers normally.
    assert_eq!(failed_login(&app, 0).await, StatusCode::OK);
}

#[tokio::test]
async fn reset_link_sets_a_new_password() {
    let app = app_with(&[]).await;
    // Made first: setting up the administrator again ends its sessions.
    let editor = signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    let target = user_named(&app, "editor@example.com").await;
    let (status, headers, page) = post_as(
        &app,
        &format!("/admin/users/{}/reset-link", target.id),
        &admin,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(headers["cache-control"], "no-store");
    let token = token_in(&page, "reset");
    let path = format!("/admin/reset/{token}");

    let (status, headers, form) = get_as(&app, &path, "").await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(headers["referrer-policy"], "same-origin");
    assert_eq!(headers["cache-control"], "no-store");
    let pw = NEW_PASSWORD.replace(' ', "+");
    let (status, _, done) = post_as(
        &app,
        &path,
        &csrf_only(&app),
        &format!("password={pw}&password_confirm={pw}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert!(done.contains("/admin/login"), "{done}");
    // Every session of the account ended; the new password works.
    let (status, _, _) = get_as(&app, "/admin", &editor).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    featherpost::services::auth::sign_in(&app.db, "editor@example.com", NEW_PASSWORD, None)
        .await
        .unwrap();
    // Used up.
    let (status, _, _) = get_as(&app, &path, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn role_lock_and_unlock_from_the_page() {
    let app = app_with(&[]).await;
    // Made first: setting up the administrator again ends its sessions.
    let editor = signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    let target = user_named(&app, "editor@example.com").await;

    // The first submit only asks, naming the new role.
    let role_path = format!("/admin/users/{}/role", target.id);
    let (status, _, ask) = post_as(&app, &role_path, &admin, "role=author").await;
    assert_eq!(status, StatusCode::OK, "{ask}");
    assert!(
        ask.contains("Đổi vai trò của editor thành Tác giả?"),
        "{ask}"
    );
    let confirm_form = format!(
        r#"<form class="sheet-confirm-form" method="post" action="/admin/users/{}/role">"#,
        target.id
    );
    assert!(ask.contains(&confirm_form), "{ask}");
    assert!(
        ask.contains(r#"<input type="hidden" name="role" value="author">"#),
        "{ask}"
    );
    assert!(
        ask.contains(r#"<input type="hidden" name="confirm" value="1">"#),
        "{ask}"
    );
    assert!(
        ask.contains(&format!(r#"href="/admin/users/{}">Huỷ</a>"#, target.id)),
        "{ask}"
    );
    assert!(!ask.contains(r#"id="person-role""#), "{ask}");
    assert_eq!(user_named(&app, "editor@example.com").await.role, "editor");
    let (status, _, _) = get_as(&app, "/admin", &editor).await;
    assert_eq!(status, StatusCode::OK, "asking signs nobody out");

    // The second submit saves.
    let (status, headers, _) = post_as(&app, &role_path, &admin, "role=author&confirm=1").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, _, page) = get_as(&app, &headers["location"], &admin).await;
    assert!(page.contains("Đã lưu vai trò"), "{page}");
    assert_eq!(user_named(&app, "editor@example.com").await.role, "author");
    // The role change signed the person out.
    let (status, _, _) = get_as(&app, "/admin", &editor).await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let (status, _, _) = post_as(
        &app,
        &format!("/admin/users/{}/lock", target.id),
        &admin,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, _, page) = get_as(&app, "/admin/users", &admin).await;
    assert!(page.contains("Đã khoá"), "{page}");
    assert!(page.contains("Mở khoá"), "{page}");

    let (status, _, _) = post_as(
        &app,
        &format!("/admin/users/{}/unlock", target.id),
        &admin,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        user_named(&app, "editor@example.com")
            .await
            .disabled_at
            .is_none()
    );

    // The mobile sheet of a person shows the role cards and the actions.
    let (status, _, sheet) = get_as(&app, &format!("/admin/users/{}", target.id), &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(sheet.contains("Lưu vai trò"), "{sheet}");
    assert!(sheet.contains("Tạo link đặt lại mật khẩu"), "{sheet}");
    assert!(
        sheet.contains("Đổi vai trò hoặc khoá sẽ hỏi lại một lần, rồi đăng xuất"),
        "{sheet}"
    );
}

#[tokio::test]
async fn sheet_asks_once_more_before_locking() {
    let app = app_with(&[]).await;
    let _editor = signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    let target = user_named(&app, "editor@example.com").await;
    let sheet_path = format!("/admin/users/{}", target.id);
    let (_, _, sheet) = get_as(&app, &sheet_path, &admin).await;
    // The sheet's "Khoá tài khoản" only opens the question.
    let ask = format!(r#"href="/admin/users/{}?confirm=lock""#, target.id);
    assert!(sheet.contains(&ask), "{sheet}");

    let (status, _, confirm) = get_as(&app, &format!("{sheet_path}?confirm=lock"), &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(confirm.contains("Khoá tài khoản của editor?"), "{confirm}");
    let lock_form = format!(
        r#"<form class="sheet-confirm-form" method="post" action="/admin/users/{}/lock">"#,
        target.id
    );
    assert!(confirm.contains(&lock_form), "{confirm}");
    assert!(
        confirm.contains(&format!(r#"href="/admin/users/{}">Huỷ</a>"#, target.id)),
        "{confirm}"
    );
    assert!(!confirm.contains(&ask), "{confirm}");
    // Under the question the role is shown, not offered.
    assert!(!confirm.contains(r#"id="person-role""#), "{confirm}");
    assert!(
        confirm.contains(r#"<p class="member-role"><strong>Biên tập viên</strong>"#),
        "{confirm}"
    );
    // Asking locks nothing.
    assert!(
        user_named(&app, "editor@example.com")
            .await
            .disabled_at
            .is_none()
    );

    // Nothing to ask for your own account.
    let me = admin_user(&app).await;
    let (_, _, own) = get_as(
        &app,
        &format!("/admin/users/{}?confirm=lock", me.id),
        &admin,
    )
    .await;
    assert!(!own.contains("sheet-confirm-form"), "{own}");
}

#[tokio::test]
async fn sheet_shows_join_date_and_post_count() {
    let app = app_with(&[]).await;
    let _editor = signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    let target = user_named(&app, "editor@example.com").await;
    let path = format!("/admin/users/{}", target.id);
    let (_, _, sheet) = get_as(&app, &path, &admin).await;
    // The template escapes `/`.
    let sheet = sheet.replace("&#x2f;", "/");
    let joined = sheet.split("tham gia ").nth(1).expect("join date");
    let date: Vec<&str> = joined[..10].split('/').collect();
    assert_eq!(
        date.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [2, 2, 4],
        "{joined}"
    );
    assert!(joined[10..].starts_with(" · 0 bài"), "{joined}");

    // Posts in the trash do not count.
    featherpost::services::posts::create(&app.db, &target)
        .await
        .unwrap();
    let gone = featherpost::services::posts::create(&app.db, &target)
        .await
        .unwrap();
    featherpost::services::posts::trash(&app.db, &target, gone)
        .await
        .unwrap();
    let (_, _, sheet) = get_as(&app, &path, &admin).await;
    assert!(sheet.contains(" · 1 bài"), "{sheet}");
    let english = [
        ("accept-language", &b"en"[..]),
        ("cookie", admin.as_bytes()),
    ];
    let (_, _, sheet) = get_with(&app, HOST, &path, &english).await;
    assert!(sheet.contains(" · 1 post<"), "{sheet}");
    assert!(sheet.contains("joined "), "{sheet}");
}

#[tokio::test]
async fn members_summary_counts_in_english() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let english = [
        ("accept-language", &b"en"[..]),
        ("cookie", admin.as_bytes()),
    ];
    let (_, _, page) = get_with(&app, HOST, "/admin/users", &english).await;
    assert!(page.contains("1 account · 0 pending invites"), "{page}");
    post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "display_name=Lan&role=author",
    )
    .await;
    let (_, _, page) = get_with(&app, HOST, "/admin/users", &english).await;
    assert!(page.contains("1 account · 1 pending invite<"), "{page}");
    post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "display_name=Ha&role=author",
    )
    .await;
    let (_, _, page) = get_with(&app, HOST, "/admin/users", &english).await;
    assert!(page.contains("1 account · 2 pending invites"), "{page}");
}

#[tokio::test]
async fn own_account_cannot_be_changed_and_the_last_admin_is_marked() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let me = admin_user(&app).await;
    let (_, _, page) = get_as(&app, "/admin/users", &admin).await;
    assert!(
        page.contains("Quản trị viên duy nhất, không đổi được"),
        "{page}"
    );
    assert!(page.contains("Bạn"), "{page}");

    let (status, headers, _) =
        post_as(&app, &format!("/admin/users/{}/lock", me.id), &admin, "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, _, page) = get_as(&app, &headers["location"], &admin).await;
    assert!(page.contains(r#"role="alert""#), "{page}");
    assert!(admin_user(&app).await.disabled_at.is_none());

    // Your own role: no question to ask, refused asked or confirmed.
    let own_role = format!("/admin/users/{}/role", me.id);
    for body in ["role=editor", "role=editor&confirm=1"] {
        let (status, headers, page) = post_as(&app, &own_role, &admin, body).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}: {page}");
        assert_eq!(headers["location"], "/admin/users?error=self", "{body}");
    }
    assert_eq!(admin_user(&app).await.role, "admin");

    // An unknown person is the admin 404.
    let (status, _, _) = post_as(&app, "/admin/users/9999/lock", &admin, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for body in ["role=editor", "role=editor&confirm=1"] {
        let (status, _, _) = post_as(&app, "/admin/users/9999/role", &admin, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
}

#[tokio::test]
async fn members_entry_only_for_admins() {
    let app = app_with(&[]).await;
    let editor = signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    for path in ["/admin", "/admin/more"] {
        let (_, _, page) = get_as(&app, path, &admin).await;
        assert!(page.contains(r#"href="/admin/users""#), "{path}: {page}");
        let (_, _, page) = get_as(&app, path, &editor).await;
        assert!(!page.contains(r#"href="/admin/users""#), "{path}: {page}");
    }
}

#[tokio::test]
async fn email_step_shows_the_link_again_unstored() {
    let app = app_with(&[
        ("SMTP_URL", "smtps://mail.example.com"),
        ("SMTP_FROM", "blog@example.com"),
    ])
    .await;
    let admin = signed_in(&app).await;
    let actor = admin_user(&app).await;
    let link = accounts::invite(&app.db, &actor, "Lan", Role::Author, jiff::Timestamp::now())
        .await
        .unwrap();
    // A bad address is refused before anything is sent.
    let (status, headers, page) = post_as(
        &app,
        &format!("/admin/users/invites/{}/email", link.id),
        &admin,
        &format!("token={}&to=not-an-address", link.token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{page}");
    assert_eq!(headers["cache-control"], "no-store");
    assert!(
        page.contains(&format!("/admin/invite/{}", link.token)),
        "{page}"
    );
    // A token that is not a live invite is the admin 404.
    let (status, _, _) = post_as(
        &app,
        &format!("/admin/users/invites/{}/email", link.id),
        &admin,
        &format!("token={}&to=a%40example.com", "ef".repeat(32)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
