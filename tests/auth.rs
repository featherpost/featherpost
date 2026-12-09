mod common;

use axum::http::StatusCode;

use common::*;

#[tokio::test]
async fn admin_requires_sign_in() {
    let app = app_with(&[]).await;
    let (status, headers, _) = get(&app, "localhost", "/admin").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin/login?next=%2Fadmin");
    let (_, headers, _) = get(&app, "localhost", "/admin/more?x=1").await;
    assert_eq!(
        headers["location"],
        "/admin/login?next=%2Fadmin%2Fmore%3Fx%3D1"
    );
}

#[tokio::test]
async fn invalid_session_cookie_is_rejected() {
    let app = app_with(&[]).await;
    let (status, _, _) = get_with(
        &app,
        "localhost",
        "/admin",
        &[("cookie", b"fp_session=deadbeef")],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn signed_in_admin_sees_dashboard_with_no_store() {
    let app = app_with(&[]).await;
    let (status, headers, _) = get_signed_in(&app, "localhost", "/admin", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
}

#[tokio::test]
async fn assets_stay_public_and_cacheable() {
    let app = app_with(&[]).await;
    let (status, headers, _) = get(&app, "localhost", "/admin/assets/admin.css").await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(headers["cache-control"], "no-store");
}

#[tokio::test]
async fn admin_headers_in_single_and_local_modes() {
    let single = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", "myblog.test")]).await;
    let local = app_with(&[]).await;
    for (app, host) in [(&single, "myblog.test"), (&local, "localhost")] {
        let (_, headers, _) = get(app, host, "/admin/login").await;
        assert!(
            headers["content-security-policy"].contains("frame-ancestors 'none'"),
            "{host}"
        );
        assert_eq!(headers["x-robots-tag"], "noindex, nofollow", "{host}");
    }
    // Public pages do not get the admin headers.
    let (_, headers, _) = get(&single, "myblog.test", "/").await;
    assert!(!headers.contains_key("x-robots-tag"));
}

#[tokio::test]
async fn unsafe_requests_need_same_origin() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = format!("_csrf={CSRF}");
    let send = |origin: Option<&'static str>| {
        let (app, cookie, body) = (&app, cookie.clone(), body.clone());
        async move { post_form(app, "localhost", "/admin/logout", &cookie, &body, origin).await }
    };
    assert_eq!(send(None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        send(Some("https://evil.test")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(send(Some("null")).await.0, StatusCode::FORBIDDEN);
    assert_ne!(
        send(Some("http://localhost")).await.0,
        StatusCode::FORBIDDEN
    );

    // Referer is accepted when Origin is missing.
    let (status, _, _) = common::send(
        &app,
        axum::http::Method::POST,
        "localhost",
        "/admin/logout",
        &[
            ("content-type", b"application/x-www-form-urlencoded"),
            ("cookie", cookie.as_bytes()),
            ("referer", b"http://localhost/admin"),
        ],
        &body,
        None,
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
#[ignore = "enabled in Task 8, when every POST route exists"]
async fn csrf_required_on_every_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for path in [
        "/admin/login",
        "/admin/setup",
        "/admin/logout",
        "/admin/settings/password",
        "/admin/settings/preferences",
        "/admin/settings/sessions",
    ] {
        let origin = Some("http://localhost");
        let (status, _, _) = post_form(&app, "localhost", path, &cookie, "x=1", origin).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} without _csrf");
        let (status, _, _) = post_form(
            &app,
            "localhost",
            path,
            &cookie,
            "_csrf=other-value",
            origin,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} with wrong _csrf");
    }
}

#[tokio::test]
async fn csrf_checked_on_logout() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let origin = Some("http://localhost");
    let (status, _, _) = post_form(&app, "localhost", "/admin/logout", &cookie, "", origin).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = post_form(
        &app,
        "localhost",
        "/admin/logout",
        &cookie,
        "_csrf=nope",
        origin,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn post_without_session_is_unauthorized() {
    let app = app_with(&[]).await;
    let cookie = format!("fp_csrf={CSRF}");
    let body = format!("_csrf={CSRF}");
    let (status, _, _) = post_form(
        &app,
        "localhost",
        "/admin/logout",
        &cookie,
        &body,
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

const VI: (&str, &[u8]) = ("accept-language", b"vi");

fn setup_body(token: &str, password: &str) -> String {
    format!(
        "_csrf={CSRF}&token={token}&email=owner%40example.com&display_name=Owner\
         &password={p}&password_confirm={p}&site_title=Nh%E1%BA%ADt+k%C3%BD",
        p = password.replace(' ', "+")
    )
}

fn csrf_cookie(app: &TestApp) -> String {
    format!("{}={CSRF}", csrf_name(app))
}

#[tokio::test]
async fn setup_with_right_token_creates_admin() {
    let app = app_with(&[]).await;
    let token = app.state.issue_setup_token();
    let (status, headers, body) = get_with(
        &app,
        "localhost",
        &format!("/admin/setup?token={token}"),
        &[VI],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Cài đặt Featherpost"));
    assert!(headers["set-cookie"].contains("fp_csrf="));

    let origin = Some("http://localhost");
    let (status, headers, _) = post_form(
        &app,
        "localhost",
        "/admin/setup",
        &csrf_cookie(&app),
        &setup_body(&token, PASSWORD),
        origin,
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin");
    let session = headers["set-cookie"].split(';').next().unwrap().to_string();
    assert!(session.starts_with("fp_session="));
    let (status, _, _) = get_with(
        &app,
        "localhost",
        "/admin",
        &[("cookie", session.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let title = featherpost::services::settings::site_title(&app.db)
        .await
        .unwrap();
    assert_eq!(title, "Nhật ký");
}

#[tokio::test]
async fn setup_wrong_or_missing_token_is_404() {
    let app = app_with(&[]).await;
    let _token = app.state.issue_setup_token();
    for path in ["/admin/setup", "/admin/setup?token=wrong"] {
        let (status, _, _) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    let (status, _, _) = post_form(
        &app,
        "localhost",
        "/admin/setup",
        &csrf_cookie(&app),
        &setup_body("wrong", PASSWORD),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn setup_is_gone_after_admin_exists() {
    let app = app_with(&[]).await;
    let token = app.state.issue_setup_token();
    let body = setup_body(&token, PASSWORD);
    let origin = Some("http://localhost");
    let first = post_form(
        &app,
        "localhost",
        "/admin/setup",
        &csrf_cookie(&app),
        &body,
        origin,
    )
    .await;
    assert_eq!(first.0, StatusCode::SEE_OTHER);
    let replay = post_form(
        &app,
        "localhost",
        "/admin/setup",
        &csrf_cookie(&app),
        &body,
        origin,
    )
    .await;
    assert_eq!(replay.0, StatusCode::NOT_FOUND);
    let (status, _, _) = get(&app, "localhost", &format!("/admin/setup?token={token}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        featherpost::repo::users::count(&app.db.read).await.unwrap(),
        1
    );
}

#[tokio::test]
async fn setup_errors_keep_fields() {
    let app = app_with(&[]).await;
    let token = app.state.issue_setup_token();
    let (status, _, body) = send(
        &app,
        axum::http::Method::POST,
        "localhost",
        "/admin/setup",
        &[
            ("content-type", b"application/x-www-form-urlencoded"),
            ("cookie", csrf_cookie(&app).as_bytes()),
            ("origin", b"http://localhost"),
            VI,
        ],
        &setup_body(&token, "shortpw"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("owner@example.com"));
    assert!(body.contains("Mật khẩu cần ít nhất 12 ký tự."));
    assert!(!body.contains("shortpw"));
}

fn login_body(email: &str, password: &str, next: &str) -> String {
    format!(
        "_csrf={CSRF}&email={}&password={}&next={}",
        email.replace('@', "%40"),
        password.replace(' ', "+"),
        featherpost_encode(next)
    )
}

fn featherpost_encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

async fn with_admin(app: &TestApp) {
    featherpost::services::users::create_or_reset_admin(&app.db, EMAIL, "Admin", PASSWORD)
        .await
        .unwrap();
}

async fn login(app: &TestApp, email: &str, password: &str, next: &str) -> Reply {
    post_form_from(
        app,
        "localhost",
        "/admin/login",
        &csrf_cookie(app),
        &login_body(email, password, next),
        &[],
        None,
    )
    .await
}

#[tokio::test]
async fn login_success_redirects_to_next() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let (status, headers, _) = login(&app, EMAIL, PASSWORD, "/admin/more").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin/more");
    let session = set_cookie(&headers, "fp_session")
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let (status, _, _) = get_with(
        &app,
        "localhost",
        "/admin/more",
        &[("cookie", session.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn login_rejects_unsafe_next() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    for next in [
        "//evil.test",
        "https://evil.test",
        "/blog",
        "/admin\\@evil",
        "/admin\r\nx: y",
    ] {
        let (status, headers, _) = login(&app, EMAIL, PASSWORD, next).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{next:?}");
        assert_eq!(headers["location"], "/admin", "{next:?}");
    }
}

#[tokio::test]
async fn login_wrong_password_same_message_as_unknown_email() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let (s1, _, wrong) = login(&app, EMAIL, "wrong password here", "").await;
    let (s2, _, unknown) = login(&app, "nobody@example.com", "wrong password here", "").await;
    assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK));
    assert!(wrong.contains("Wrong email or password."));
    assert!(unknown.contains("Wrong email or password."));
    assert_eq!(
        wrong.replace(EMAIL, "X"),
        unknown.replace("nobody@example.com", "X")
    );
}

#[tokio::test]
async fn login_locks_after_five_failures() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    for _ in 0..5 {
        let (status, _, _) = login(&app, EMAIL, "wrong password here", "").await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, _, body) = login(&app, EMAIL, "wrong password here", "").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body.contains("Too many attempts. Try again in 1 min."));
    let (status, _, _) = login(&app, EMAIL, PASSWORD, "").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn login_ip_lock_across_emails() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let proxy: std::net::SocketAddr = "127.0.0.1:40000".parse().unwrap();
    let attempt = |email: String, xff: &'static [u8]| {
        let app = &app;
        async move {
            post_form_from(
                app,
                "localhost",
                "/admin/login",
                &csrf_cookie(app),
                &login_body(&email, "wrong password here", ""),
                &[("x-forwarded-for", xff)],
                Some(proxy),
            )
            .await
            .0
        }
    };
    for i in 0..5 {
        assert_eq!(
            attempt(format!("u{i}@example.com"), b"203.0.113.7").await,
            StatusCode::OK
        );
    }
    assert_eq!(
        attempt("other@example.com".into(), b"203.0.113.7").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Another client behind the same proxy is not locked.
    assert_eq!(
        attempt("other@example.com".into(), b"198.51.100.4").await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn logout_ends_session() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, headers, _) = post_form_from(
        &app,
        "localhost",
        "/admin/logout",
        &cookie,
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin/login");
    assert!(
        set_cookie(&headers, "fp_session")
            .unwrap()
            .contains("Max-Age=0")
    );
    let (status, _, _) = get_with(
        &app,
        "localhost",
        "/admin",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn login_page_shows_setup_hint_only_before_setup() {
    let app = app_with(&[]).await;
    let (status, headers, body) = get(&app, "localhost", "/admin/login").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("First install?"));
    assert!(body.contains("Sign in to the admin"));
    assert!(set_cookie(&headers, "fp_csrf").is_some());
    with_admin(&app).await;
    let (_, _, body) = get(&app, "localhost", "/admin/login").await;
    assert!(!body.contains("First install?"));
}

#[tokio::test]
async fn login_page_redirects_when_signed_in() {
    let app = app_with(&[]).await;
    let (status, headers, _) =
        get_signed_in(&app, "localhost", "/admin/login?next=%2Fadmin%2Fmore", &[]).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin/more");
}

#[tokio::test]
async fn split_cookies_are_host_prefixed() {
    let app = split_app().await;
    with_admin(&app).await;
    let (status, headers, _) = post_form_from(
        &app,
        "admin.example.com",
        "/admin/login",
        &format!("__Host-csrf={CSRF}"),
        &login_body(EMAIL, PASSWORD, ""),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = set_cookie(&headers, "__Host-session").unwrap();
    for part in ["Path=/", "HttpOnly", "Secure", "SameSite=Lax"] {
        assert!(cookie.contains(part), "{cookie} lacks {part}");
    }
    assert!(!cookie.contains("Domain"));
}

#[tokio::test]
async fn local_cookies_are_not_secure() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let (_, headers, _) = login(&app, EMAIL, PASSWORD, "").await;
    let cookie = set_cookie(&headers, "fp_session").unwrap();
    assert!(cookie.contains("HttpOnly") && !cookie.contains("Secure"));
}
