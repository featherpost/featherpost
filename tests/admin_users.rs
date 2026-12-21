//! The members screen (Thành viên) and the public invite and reset pages.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use featherpost::repo;
use featherpost::security::permissions::Role;
use featherpost::services::accounts;
use featherpost::services::google::IdClaims;

const HOST: &str = "localhost";
const VI: (&str, &[u8]) = ("accept-language", b"vi");
const DEAD: &str = "Lời mời không còn hiệu lực, hãy xin link mới";
const NEW_PASSWORD: &str = "a long new passphrase here";

/// The app with a Google client, so invites can be made (they are accepted
/// only with Google); local mode on `localhost`, where Google works.
async fn members_app(extra: &[(&str, &str)]) -> TestApp {
    let mut vars = vec![
        ("GOOGLE_CLIENT_ID", "cid.apps.googleusercontent.com"),
        ("GOOGLE_CLIENT_SECRET", "client-secret-value"),
    ];
    vars.extend_from_slice(extra);
    app_with(&vars).await
}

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

/// Join through the invite `link_id` as the Google account of `email`
/// (the services Google's callback and the setup page call).
async fn join(app: &TestApp, link_id: i64, email: &str, username: &str) {
    let now = jiff::Timestamp::now();
    let claims = IdClaims {
        sub: format!("sub-{username}"),
        email: email.to_string(),
        name: None,
    };
    let setup = accounts::check_invite_google(&app.db, link_id, &claims, now)
        .await
        .unwrap();
    accounts::accept_invite(
        &app.db, &setup, username, username, PASSWORD, PASSWORD, None, now,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn admin_invites_and_person_joins() {
    let app = members_app(&[]).await;
    let admin = signed_in(&app).await;
    let (status, shown_headers, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=Lan%40Gmail.com&role=author",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(shown_headers["cache-control"], "no-store");
    assert!(page.contains("Đã tạo link mời cho lan@gmail.com"), "{page}");
    let token = token_in(&page, "invite");
    assert_eq!(token.len(), 64);

    let (status, headers, form) = get_as(&app, &format!("/admin/invite/{token}"), "").await;
    assert_eq!(status, StatusCode::OK, "{form}");
    // No username and password form: an invite is accepted with Google.
    assert!(!form.contains(r#"name="password""#), "{form}");
    assert_eq!(headers["referrer-policy"], "same-origin");
    assert_eq!(headers["cache-control"], "no-store");
    // Nothing to post to the link itself.
    let (status, _, _) = post_as(
        &app,
        &format!("/admin/invite/{token}"),
        &csrf_only(&app),
        "username=lan&password=x",
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    let actor = admin_user(&app).await;
    let pending = accounts::list(&app.db, &actor, jiff::Timestamp::now())
        .await
        .unwrap()
        .invites;
    join(&app, pending[0].id, "lan@gmail.com", "lan").await;
    let (_, _, members) = get_as(&app, "/admin/users", &admin).await;
    assert!(members.contains("@lan"), "{members}");
    assert!(members.contains("Tác giả ·"), "{members}");
    assert!(
        members.contains("2 tài khoản · 0 lời mời đang chờ"),
        "{members}"
    );
}

#[tokio::test]
async fn invite_form_errors_keep_the_typed_values() {
    let app = members_app(&[]).await;
    let admin = signed_in(&app).await;
    let (status, _, body) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=not-an-address&role=editor",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains(r#"value="not-an-address""#), "{body}");
    assert!(body.contains("Nhập một địa chỉ email"), "{body}");
    let (status, _, _) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=lan%40gmail.com&role=editor",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=LAN%40gmail.com&role=author",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body.contains("Đã có lời mời đang chờ cho địa chỉ này."),
        "{body}"
    );
}

#[tokio::test]
async fn dead_link_page_is_the_same() {
    let app = members_app(&[]).await;
    signed_in(&app).await;
    let actor = admin_user(&app).await;
    let now = jiff::Timestamp::now();
    let used = accounts::invite(&app.db, &actor, "used@gmail.com", Role::Author, now)
        .await
        .unwrap();
    join(&app, used.id, "used@gmail.com", "used").await;
    let old = now - jiff::SignedDuration::from_hours(49);
    let expired = accounts::invite(&app.db, &actor, "old@gmail.com", Role::Author, old)
        .await
        .unwrap();
    let revoked = accounts::invite(&app.db, &actor, "gone@gmail.com", Role::Author, now)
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
}

#[tokio::test]
async fn pending_invite_list_never_shows_link() {
    let app = members_app(&[]).await;
    let admin = signed_in(&app).await;
    let (_, _, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=ha%40gmail.com&role=editor",
    )
    .await;
    let token = token_in(&page, "invite");
    let (status, _, members) = get_as(&app, "/admin/users", &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(members.contains("Lời mời đang chờ"), "{members}");
    assert!(
        members.contains("ha@gmail.com · Biên tập viên"),
        "{members}"
    );
    assert!(members.contains("chưa dùng"), "{members}");
    assert!(!members.contains("/admin/invite/"), "{members}");
    assert!(!members.contains(&token));
}

#[tokio::test]
async fn renew_and_revoke_invites() {
    let app = members_app(&[]).await;
    let admin = signed_in(&app).await;
    let actor = admin_user(&app).await;
    let link = accounts::invite(
        &app.db,
        &actor,
        "ha@gmail.com",
        Role::Author,
        jiff::Timestamp::now(),
    )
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
    let app = members_app(&[]).await;
    let admin = signed_in(&app).await;
    let (_, _, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=lan%40gmail.com&role=author",
    )
    .await;
    assert!(page.contains("/admin/invite/"), "{page}");
    assert!(!page.contains("Gửi tới"), "{page}");

    let app = members_app(&[
        ("SMTP_URL", "smtps://mail.example.com"),
        ("SMTP_FROM", "blog@example.com"),
    ])
    .await;
    let admin = signed_in(&app).await;
    let (_, _, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=lan%40gmail.com&role=author",
    )
    .await;
    // The invite goes to its own address: one button, no address to type.
    assert!(page.contains("Gửi tới lan@gmail.com"), "{page}");
    assert!(!page.contains(r#"name="to""#), "{page}");
    assert!(page.contains("Chia sẻ…"), "{page}");
}

#[tokio::test]
async fn editor_gets_404_on_users_pages() {
    let app = members_app(&[]).await;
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
            let (status, _, _) =
                post_as(&app, &path, &cookie, "email=x%40gmail.com&role=admin").await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{role} POST {path}");
        }
    }
    let after = admin_user(&app).await;
    assert_eq!(after.role, "admin");
    assert!(after.disabled_at.is_none());
}

#[tokio::test]
async fn invite_page_rate_limited() {
    let app = members_app(&[]).await;
    let path = format!("/admin/invite/{}", "cd".repeat(32));
    let reset = format!("/admin/reset/{}", "cd".repeat(32));
    let body = format!(
        "_csrf={CSRF}&password={0}&password_confirm={0}",
        "x".repeat(12)
    );
    let peer: std::net::SocketAddr = "203.0.113.9:5000".parse().unwrap();
    // Failed posts to a link page lock the client out of the invite page too.
    for _ in 0..5 {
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
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let cookie = csrf_only(&app);
    let headers: [(&str, &[u8]); 2] = [VI, ("cookie", cookie.as_bytes())];
    let (status, _, page) = send(&app, Method::GET, HOST, &path, &headers, "", Some(peer)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(page.contains("Thử quá nhiều lần"), "{page}");
    // Another client is not locked.
    let other: std::net::SocketAddr = "198.51.100.4:5000".parse().unwrap();
    let (status, _, _) = send(&app, Method::GET, HOST, &path, &headers, "", Some(other)).await;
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
async fn a_password_reset_keeps_earlier_sign_in_failures() {
    let app = members_app(&[]).await;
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
    let app = members_app(&[]).await;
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
    let app = members_app(&[]).await;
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
    let app = members_app(&[]).await;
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
    let app = members_app(&[]).await;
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
    // The sheet's actions give way to the question.
    assert!(
        !confirm.contains(r#"class="list sheet-actions""#),
        "{confirm}"
    );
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
    let app = members_app(&[]).await;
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
    let app = members_app(&[]).await;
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
        "email=lan%40gmail.com&role=author",
    )
    .await;
    let (_, _, page) = get_with(&app, HOST, "/admin/users", &english).await;
    assert!(page.contains("1 account · 1 pending invite<"), "{page}");
    post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=ha%40gmail.com&role=author",
    )
    .await;
    let (_, _, page) = get_with(&app, HOST, "/admin/users", &english).await;
    assert!(page.contains("1 account · 2 pending invites"), "{page}");
}

#[tokio::test]
async fn own_account_cannot_be_changed_and_the_last_admin_is_marked() {
    let app = members_app(&[]).await;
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
    let app = members_app(&[]).await;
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
    let app = members_app(&[
        ("SMTP_URL", "smtps://mail.example.com"),
        ("SMTP_FROM", "blog@example.com"),
    ])
    .await;
    signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    let actor = admin_user(&app).await;
    let target = user_named(&app, "editor@example.com").await;
    let now = jiff::Timestamp::now();
    let reset = accounts::create_reset_link(&app.db, &actor, target.id, now)
        .await
        .unwrap();
    // A bad address is refused before anything is sent.
    let (status, headers, page) = post_as(
        &app,
        &format!("/admin/users/{}/reset-link/email", target.id),
        &admin,
        &format!("token={}&to=not-an-address", reset.token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{page}");
    assert_eq!(headers["cache-control"], "no-store");
    assert!(
        page.contains(&format!("/admin/reset/{}", reset.token)),
        "{page}"
    );
    // A token that is not a live invite is the admin 404.
    let link = accounts::invite(&app.db, &actor, "lan@gmail.com", Role::Author, now)
        .await
        .unwrap();
    let (status, _, _) = post_as(
        &app,
        &format!("/admin/users/invites/{}/email", link.id),
        &admin,
        &format!("token={}&to=a%40example.com", "ef".repeat(32)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn invite_dialog_asks_for_the_google_email() {
    let app = members_app(&[]).await;
    let admin = signed_in(&app).await;
    let (status, _, page) = get_as(&app, "/admin/users/invite", &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains(r#"<label for="invite-email">Email Google của người được mời</label>"#),
        "{page}"
    );
    assert!(page.contains(r#"name="email" type="email""#), "{page}");
    assert!(page.contains(">Tạo lời mời</button>"), "{page}");
    // No name to type: the person picks it after Google.
    assert!(!page.contains(r#"name="display_name""#), "{page}");
}

#[tokio::test]
async fn linked_people_show_google_and_can_be_unlinked_by_others() {
    let app = members_app(&[]).await;
    signed_in_as(&app, "editor").await;
    signed_in_as(&app, "author").await;
    let admin = signed_in(&app).await;
    let me = admin_user(&app).await;
    let editor = user_named(&app, "editor@example.com").await;
    let author = user_named(&app, "author@example.com").await;
    for (user, email) in [(&editor, "minh.le@gmail.com"), (&me, "root@gmail.com")] {
        repo::user_identities::insert(
            &app.db.write,
            user.id,
            "google",
            user.username.as_str(),
            email,
        )
        .await
        .unwrap();
    }
    let (_, _, page) = get_as(&app, "/admin/users", &admin).await;
    assert!(page.contains("minh.le@gmail.com"), "{page}");
    assert!(page.contains("class=\"google-mark\""), "{page}");
    // "Gỡ liên kết Google" for a linked person only, never for yourself;
    // it opens a question, as locking does.
    let ask = |id: i64| format!("href=\"/admin/users/{id}?confirm=unlink\"");
    let unlink = |id: i64| format!("action=\"/admin/users/{id}/google/unlink\"");
    assert!(page.contains(&ask(editor.id)), "{page}");
    assert!(!page.contains(&ask(author.id)), "{page}");
    assert!(!page.contains(&ask(me.id)), "{page}");
    assert!(!page.contains(&unlink(editor.id)), "{page}");
    assert_eq!(page.matches("Gỡ liên kết Google</a>").count(), 1, "{page}");
    let lock_now = format!("action=\"/admin/users/{}/lock\"", editor.id);
    assert!(!page.contains(&lock_now), "{page}");

    // The person sheet (phones) names the address and offers the same.
    let (_, _, sheet) = get_as(&app, &format!("/admin/users/{}", editor.id), &admin).await;
    assert!(sheet.contains("minh.le@gmail.com"), "{sheet}");
    assert!(sheet.contains(&ask(editor.id)), "{sheet}");
    let (_, _, sheet) = get_as(&app, &format!("/admin/users/{}", author.id), &admin).await;
    assert!(!sheet.contains(&ask(author.id)), "{sheet}");

    // The question names the address and posts the unlink; asking
    // changes nothing.
    let question = format!("/admin/users/{}?confirm=unlink", editor.id);
    let (status, _, confirm) = get_as(&app, &question, &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        confirm.contains("Gỡ liên kết Google của editor?"),
        "{confirm}"
    );
    assert!(
        confirm.contains("minh.le@gmail.com không đăng nhập"),
        "{confirm}"
    );
    assert!(confirm.contains(&unlink(editor.id)), "{confirm}");
    assert!(!confirm.contains(r#"id="person-role""#), "{confirm}");
    // No question for someone without Google, or for yourself.
    for id in [author.id, me.id] {
        let (_, _, sheet) =
            get_as(&app, &format!("/admin/users/{id}?confirm=unlink"), &admin).await;
        assert!(!sheet.contains(&unlink(id)), "{sheet}");
    }

    // Your own link is unlinked in Settings: a message that says so.
    let (status, headers, _) = post_as(&app, &unlink_path(me.id), &admin, "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin/users?error=google_self");
    let (_, _, page) = get_as(&app, &headers["location"], &admin).await;
    assert!(
        page.contains("Bạn gỡ liên kết Google của chính mình trong Cài đặt"),
        "{page}"
    );
    assert!(!page.contains("Bạn không đổi được vai trò"), "{page}");
}

fn unlink_path(id: i64) -> String {
    format!("/admin/users/{id}/google/unlink")
}

#[tokio::test]
async fn without_google_nobody_can_be_invited() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let (_, _, page) = get_as(&app, "/admin/users", &admin).await;
    assert!(
        page.contains("Cần cấu hình đăng nhập Google để mời thành viên"),
        "{page}"
    );
    assert!(page.contains(r#"type="button" disabled"#), "{page}");
    assert!(!page.contains(r#"href="/admin/users/invite""#), "{page}");

    let (status, _, page) = get_as(&app, "/admin/users/invite", &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!page.contains(r#"id="invite-email""#), "{page}");

    // The form posted anyway: refused, nothing made.
    let (status, _, page) = post_as(
        &app,
        "/admin/users/invite",
        &admin,
        "email=lan%40gmail.com&role=author",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{page}");
    assert!(
        page.contains(r#"<p class="alert" role="alert">Cần cấu hình đăng nhập Google"#),
        "{page}"
    );
    assert!(!page.contains("/admin/invite/"), "{page}");
    let actor = admin_user(&app).await;
    let members = accounts::list(&app.db, &actor, jiff::Timestamp::now())
        .await
        .unwrap();
    assert!(members.invites.is_empty());
}

#[tokio::test]
async fn an_old_invite_can_only_be_revoked() {
    let app = members_app(&[
        ("SMTP_URL", "smtps://mail.example.com"),
        ("SMTP_FROM", "blog@example.com"),
    ])
    .await;
    let admin = signed_in(&app).await;
    let actor = admin_user(&app).await;
    let token = "ab".repeat(32);
    let expires = featherpost::db::timestamp(jiff::Timestamp::now() + accounts::INVITE_TTL);
    let id = repo::account_links::insert(
        &app.db.write,
        "invite",
        &featherpost::security::tokens::sha256_hex(&token),
        None,
        Some("Old"),
        Some("author"),
        Some(actor.id),
        &expires,
        None,
    )
    .await
    .unwrap();
    let (_, _, page) = get_as(&app, "/admin/users", &admin).await;
    assert!(page.contains("lời mời cũ, chỉ huỷ được"), "{page}");
    assert!(
        !page.contains(&format!("/admin/users/invites/{id}/renew")),
        "{page}"
    );
    assert!(
        page.contains(&format!("/admin/users/invites/{id}/revoke")),
        "{page}"
    );

    // Renewing or emailing it anyway: a notice, not an error page.
    for (path, body) in [
        (format!("/admin/users/invites/{id}/renew"), String::new()),
        (
            format!("/admin/users/invites/{id}/email"),
            format!("token={token}&to=a%40example.com"),
        ),
    ] {
        let (status, headers, page) = post_as(&app, &path, &admin, &body).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{path}: {page}");
        assert_eq!(
            headers["location"], "/admin/users?error=invite_old",
            "{path}"
        );
    }
    let (_, _, page) = get_as(&app, "/admin/users?error=invite_old", &admin).await;
    assert!(page.contains("Lời mời này đã cũ"), "{page}");
}
