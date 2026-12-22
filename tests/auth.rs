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
            ("referer", b"https://localhost/admin"),
        ],
        &body,
        None,
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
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
async fn post_without_session_redirects_to_sign_in() {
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
    assert_eq!(status, StatusCode::SEE_OTHER);
}

const VI: (&str, &[u8]) = ("accept-language", b"vi");

fn setup_body(token: &str, password: &str) -> String {
    format!(
        "_csrf={CSRF}&token={token}&username=owner.example&display_name=Owner\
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
    assert!(body.contains("owner.example"));
    assert!(body.contains("Mật khẩu cần ít nhất 12 ký tự."));
    assert!(!body.contains("shortpw"));
}

fn login_body(username: &str, password: &str, next: &str) -> String {
    format!(
        "_csrf={CSRF}&username={}&password={}&next={}",
        username.replace('@', "%40"),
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
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
}

async fn login(app: &TestApp, username: &str, password: &str, next: &str) -> Reply {
    post_form_from(
        app,
        "localhost",
        "/admin/login",
        &csrf_cookie(app),
        &login_body(username, password, next),
        &[],
        None,
    )
    .await
}

#[tokio::test]
async fn login_success_redirects_to_next() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let (status, headers, _) = login(&app, USERNAME, PASSWORD, "/admin/more").await;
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
        let (status, headers, _) = login(&app, USERNAME, PASSWORD, next).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{next:?}");
        assert_eq!(headers["location"], "/admin", "{next:?}");
    }
}

#[tokio::test]
async fn login_wrong_password_same_message_as_unknown_username() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let (s1, _, wrong) = login(&app, USERNAME, "wrong password here", "").await;
    let (s2, _, unknown) = login(&app, "nobody@example.com", "wrong password here", "").await;
    assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK));
    assert!(wrong.contains("Wrong username or password."));
    assert!(unknown.contains("Wrong username or password."));
    assert_eq!(
        wrong.replace(USERNAME, "X"),
        unknown.replace("nobody@example.com", "X")
    );
}

#[tokio::test]
async fn login_locks_after_five_failures() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    for _ in 0..5 {
        let (status, _, _) = login(&app, USERNAME, "wrong password here", "").await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, _, body) = login(&app, USERNAME, "wrong password here", "").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body.contains("Too many attempts. Try again in 1 min."));
    let (status, _, _) = login(&app, USERNAME, PASSWORD, "").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

/// Five failures from one client, each with another username, through
/// `app` on `host` with `X-Forwarded-For: 203.0.113.7` from a loopback peer;
/// then the status of a sixth from `203.0.113.7` and of one from
/// `198.51.100.4`.
async fn ip_lock_behind_a_proxy(app: &TestApp, host: &str) -> (StatusCode, StatusCode) {
    with_admin(app).await;
    let proxy: std::net::SocketAddr = "127.0.0.1:40000".parse().unwrap();
    let attempt = |username: String, xff: &'static [u8]| async move {
        post_form_from(
            app,
            host,
            "/admin/login",
            &csrf_cookie(app),
            &login_body(&username, "wrong password here", ""),
            &[("x-forwarded-for", xff)],
            Some(proxy),
        )
        .await
        .0
    };
    for i in 0..5 {
        assert_eq!(
            attempt(format!("u{i}@example.com"), b"203.0.113.7").await,
            StatusCode::OK
        );
    }
    (
        attempt("other@example.com".into(), b"203.0.113.7").await,
        attempt("other@example.com".into(), b"198.51.100.4").await,
    )
}

#[tokio::test]
async fn login_ip_lock_across_usernames() {
    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", "myblog.test")]).await;
    let (same, other) = ip_lock_behind_a_proxy(&app, "myblog.test").await;
    assert_eq!(same, StatusCode::TOO_MANY_REQUESTS);
    // Another client behind the same proxy is not locked.
    assert_eq!(other, StatusCode::OK);
}

#[tokio::test]
async fn local_mode_does_not_trust_x_forwarded_for() {
    let app = app_with(&[]).await;
    let (same, other) = ip_lock_behind_a_proxy(&app, "localhost").await;
    assert_eq!(same, StatusCode::TOO_MANY_REQUESTS);
    // A made-up address in the header is the same client: still locked.
    assert_eq!(other, StatusCode::TOO_MANY_REQUESTS);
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
        &login_body(USERNAME, PASSWORD, ""),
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
    let (_, headers, _) = login(&app, USERNAME, PASSWORD, "").await;
    let cookie = set_cookie(&headers, "fp_session").unwrap();
    assert!(cookie.contains("HttpOnly") && !cookie.contains("Secure"));
}

async fn post_settings(app: &TestApp, cookie: &str, path: &str, fields: &str) -> Reply {
    post_form_from(
        app,
        "localhost",
        path,
        cookie,
        &format!("_csrf={CSRF}&{fields}"),
        &[],
        None,
    )
    .await
}

fn with_cookie(cookie: &str) -> [(&str, &[u8]); 1] {
    [("cookie", cookie.as_bytes())]
}

#[tokio::test]
async fn preferences_apply_on_next_page() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, headers, _) = post_settings(
        &app,
        &cookie,
        "/admin/settings/preferences",
        "locale=vi&color_mode=dark",
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers["location"],
        "/admin/settings/appearance?saved=preferences"
    );
    let mut h = with_cookie(&cookie).to_vec();
    h.push(("accept-language", b"en"));
    let (_, _, body) = get_with(&app, "localhost", "/admin", &h).await;
    assert!(body.contains(r#"lang="vi""#) && body.contains(r#"data-color-mode="dark""#));
    post_settings(
        &app,
        &cookie,
        "/admin/settings/preferences",
        "locale=auto&color_mode=system",
    )
    .await;
    let (_, _, body) = get_with(&app, "localhost", "/admin", &h).await;
    assert!(body.contains(r#"lang="en""#) && body.contains(r#"data-color-mode="system""#));
}

#[tokio::test]
async fn settings_page_shows_saved_notice() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, body) = get_with(
        &app,
        "localhost",
        "/admin/settings/appearance?saved=preferences",
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#"role="status""#) && body.contains("Đã lưu."));
    assert!(body.contains(USERNAME));
    // One section at a time: the appearance one.
    assert!(body.contains(r#"id="appearance""#) && !body.contains(r#"id="account""#));
}

#[tokio::test]
async fn password_change_signs_out_other_device() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let b = another_session(&app).await;
    let new = "a brand new passphrase";
    let fields = format!(
        "current_password={}&new_password={n}&password_confirm={n}",
        PASSWORD.replace(' ', "+"),
        n = new.replace(' ', "+")
    );
    let (status, headers, _) = post_settings(&app, &a, "/admin/settings/password", &fields).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers["location"],
        "/admin/settings/account?saved=password"
    );
    assert_eq!(
        get_with(&app, "localhost", "/admin", &with_cookie(&a))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        get_with(&app, "localhost", "/admin", &with_cookie(&b))
            .await
            .0,
        StatusCode::SEE_OTHER
    );
    assert!(
        featherpost::services::auth::sign_in(&app.db, USERNAME, new, None)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn password_change_wrong_current_is_422() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let fields = "current_password=not+the+password&new_password=a+brand+new+passphrase&password_confirm=a+brand+new+passphrase";
    let (status, _, body) = post_settings(&app, &a, "/admin/settings/password", fields).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("The current password is wrong."));
    assert!(!body.contains("not the password"));
}

#[tokio::test]
async fn revoke_sessions_keeps_current() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let b = another_session(&app).await;
    let (status, headers, _) = post_settings(&app, &a, "/admin/settings/sessions", "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers["location"],
        "/admin/settings/account?saved=sessions"
    );
    assert_eq!(
        get_with(&app, "localhost", "/admin", &with_cookie(&a))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        get_with(&app, "localhost", "/admin", &with_cookie(&b))
            .await
            .0,
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn invalid_preferences_is_422() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let (status, _, body) = post_settings(
        &app,
        &a,
        "/admin/settings/preferences",
        "locale=en&color_mode=blue",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("Choose a language and a colour mode from the list."));
}

#[tokio::test]
async fn sidebar_shows_account() {
    let app = app_with(&[]).await;
    let (_, _, body) = get_signed_in(&app, "localhost", "/admin", &[]).await;
    assert!(body.contains("Admin") && body.contains(USERNAME));
    assert!(body.contains(r#"href="/admin/settings/account""#));
}

#[tokio::test]
async fn more_page_has_logout_form() {
    let app = app_with(&[]).await;
    let (_, _, body) = get_signed_in(&app, "localhost", "/admin/more", &[]).await;
    assert!(body.contains(r#"action="/admin/logout""#));
    assert!(body.contains(&format!(r#"name="_csrf" value="{CSRF}""#)));
    assert!(body.contains(r#"href="/admin/settings""#));
}

#[tokio::test]
async fn parallel_wrong_passwords_get_at_most_five_tries() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let attempts = (0..10).map(|_| login(&app, USERNAME, "wrong password here", ""));
    let replies = futures_util_join_all(attempts).await;
    let locked = replies
        .iter()
        .filter(|r| r.0 == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert!(
        locked >= 5,
        "only {locked} of 10 parallel attempts were refused"
    );
    let tried: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'auth.login_failed'")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert!(tried <= 5, "{tried} passwords were checked");
}

async fn futures_util_join_all<F: std::future::Future>(
    futures: impl Iterator<Item = F>,
) -> Vec<F::Output> {
    let handles: Vec<_> = futures.map(Box::pin).collect();
    let mut out = Vec::new();
    // Poll all futures together so they overlap at the await points.
    let mut pending: Vec<_> = handles.into_iter().map(Some).collect();
    let mut results: Vec<Option<F::Output>> = (0..pending.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut done = true;
        for (i, slot) in pending.iter_mut().enumerate() {
            if let Some(fut) = slot {
                match fut.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => {
                        results[i] = Some(v);
                        *slot = None;
                    }
                    std::task::Poll::Pending => done = false,
                }
            }
        }
        if done {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    out.extend(results.into_iter().map(Option::unwrap));
    out
}

#[tokio::test]
async fn settings_has_sign_out_for_desktop() {
    let app = app_with(&[]).await;
    let (_, _, body) = get_signed_in(&app, "localhost", "/admin/settings", &[]).await;
    assert!(body.contains(r#"action="/admin/logout""#));
}

#[tokio::test]
async fn wrong_current_password_is_rate_limited() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let fields = "current_password=not+the+password&new_password=a+brand+new+passphrase&password_confirm=a+brand+new+passphrase";
    for _ in 0..5 {
        let (status, _, _) = post_settings(&app, &a, "/admin/settings/password", fields).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (status, _, body) = post_settings(&app, &a, "/admin/settings/password", fields).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body.contains("Too many attempts"));
}

#[tokio::test]
async fn origin_check_uses_uri_authority_without_host() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("http://localhost/admin/logout")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("cookie", &cookie)
        .header("origin", "http://localhost")
        .body(axum::body::Body::from(format!("_csrf={CSRF}")))
        .unwrap();
    let res = tower::ServiceExt::oneshot(app.router.clone(), req)
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn expired_session_post_redirects_to_sign_in() {
    let app = app_with(&[]).await;
    let (status, headers, _) = post_form_from(
        &app,
        "localhost",
        "/admin/settings/preferences",
        &format!("fp_csrf={CSRF}; fp_session=gone"),
        &format!("_csrf={CSRF}&locale=en&color_mode=dark"),
        &[("referer", b"https://localhost/admin/settings")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin/login?next=%2Fadmin%2Fsettings");
}

#[tokio::test]
async fn csrf_cookie_outlives_the_browser_session() {
    let app = app_with(&[]).await;
    let (_, headers, _) = get(&app, "localhost", "/admin/login").await;
    let cookie = set_cookie(&headers, "fp_csrf").unwrap();
    assert!(cookie.contains("Max-Age="), "{cookie}");
}

#[tokio::test]
async fn split_admin_root_redirect_has_admin_headers() {
    let app = split_app().await;
    let (status, headers, _) = get(&app, "admin.example.com", "/").await;
    assert!(status.is_redirection());
    assert!(headers["content-security-policy"].contains("frame-ancestors 'none'"));
    assert_eq!(headers["cache-control"], "no-store");
}

#[tokio::test]
async fn password_form_is_folded_until_needed() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let (_, _, body) = get_with(&app, "localhost", "/admin/settings", &with_cookie(&a)).await;
    assert!(body.contains(r#"<details class="disclosure">"#), "{body}");
    assert!(body.contains(r#"name="current_password""#));

    // A failed change opens it again, so the error is seen.
    let fields = "current_password=not+the+password&new_password=a+brand+new+passphrase&password_confirm=a+brand+new+passphrase";
    let (_, _, body) = post_settings(&app, &a, "/admin/settings/password", fields).await;
    assert!(
        body.contains(r#"<details class="disclosure" open>"#),
        "{body}"
    );
}

#[tokio::test]
async fn color_mode_labels_fit_one_line() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let (_, _, body) = get_with(
        &app,
        "localhost",
        "/admin/settings/appearance",
        &with_cookie(&a),
    )
    .await;
    assert!(body.contains(r#"role="radiogroup" aria-labelledby="color-mode-label""#));
    assert!(body.contains(">System</span>"), "{body}");
    assert!(!body.contains("Follow the system"));
}

#[tokio::test]
async fn color_mode_radios_preview_before_save() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let (_, _, body) = get_with(
        &app,
        "localhost",
        "/admin/settings/appearance",
        &with_cookie(&a),
    )
    .await;
    // admin.js switches <html data-color-mode> when one of these changes.
    for value in ["light", "dark", "system"] {
        assert!(
            body.contains(&format!(
                r#"name="color_mode" value="{value}" data-color-preview"#
            )),
            "{body}"
        );
    }
    assert!(body.contains("Save keeps it for your account"));
}

#[tokio::test]
async fn login_and_setup_ask_for_a_username() {
    let app = app_with(&[]).await;
    let (_, _, body) = get(&app, "localhost", "/admin/login").await;
    assert!(
        body.contains(r#"name="username" type="text" autocomplete="username""#),
        "{body}"
    );
    assert!(body.contains("Username"));
    assert!(!body.contains(r#"type="email""#));
}

#[tokio::test]
async fn account_shows_the_username_not_an_email_field() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    let (_, _, body) = get_with(&app, "localhost", "/admin/settings", &with_cookie(&a)).await;
    assert!(body.contains(&format!("Username: {USERNAME}")), "{body}");
    assert!(body.contains(&format!("@{USERNAME}</span>")));
    assert!(!body.contains(r#"type="email""#));
}

#[tokio::test]
async fn username_change_needs_password_and_a_free_name() {
    let app = app_with(&[]).await;
    let a = signed_in(&app).await;
    featherpost::repo::users::insert(&app.db.write, "taken", "T", None)
        .await
        .unwrap();
    let path = "/admin/settings/username";

    let (status, _, body) =
        post_settings(&app, &a, path, "username=kei.bui&current_password=not+it").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("The current password is wrong."));
    assert!(body.contains(r#"value="kei.bui""#));

    let pw = PASSWORD.replace(' ', "+");
    let (status, _, body) = post_settings(
        &app,
        &a,
        path,
        &format!("username=TAKEN&current_password={pw}"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("Another account already uses this username."));

    let (status, _, body) = post_settings(
        &app,
        &a,
        path,
        &format!("username=kei+bui&current_password={pw}"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("Use 3 to 64 letters"));

    let (status, headers, _) = post_settings(
        &app,
        &a,
        path,
        &format!("username=kei.bui&current_password={pw}"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers["location"],
        "/admin/settings/account?saved=username"
    );
    let (status, _, _) = login(&app, "Kei.Bui", PASSWORD, "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (status, _, body) = login(&app, USERNAME, PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Wrong username or password."));
}

async fn content_seq(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT seq FROM content_version WHERE id = 1")
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

#[tokio::test]
async fn sign_in_records_last_login() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let before = featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    assert!(before.last_login_at.is_none());
    featherpost::services::auth::sign_in(&app.db, USERNAME, PASSWORD, None)
        .await
        .unwrap();
    let after = featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    assert!(after.last_login_at.is_some());
}

#[tokio::test]
async fn sign_in_does_not_bump_content_version() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let before = content_seq(&app).await;
    featherpost::services::auth::sign_in(&app.db, USERNAME, PASSWORD, None)
        .await
        .unwrap();
    assert_eq!(content_seq(&app).await, before);
}

#[tokio::test]
async fn profile_change_bumps_content_version() {
    let app = app_with(&[]).await;
    with_admin(&app).await;
    let session = featherpost::services::auth::sign_in(&app.db, USERNAME, PASSWORD, None)
        .await
        .unwrap();
    let before = content_seq(&app).await;
    featherpost::services::users::change_username(&app.db, session.user_id, PASSWORD, "renamed")
        .await
        .unwrap();
    assert!(content_seq(&app).await > before);
}

#[tokio::test]
async fn sign_in_page_without_a_browser_language_uses_the_blog_language() {
    let app = app_with(&[]).await;
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
    // No Accept-Language, or none the admin speaks: the blog's language.
    for headers in [&[][..], &[("accept-language", &b"fr"[..])][..]] {
        let (status, _, body) = get_with(&app, "localhost", "/admin/login", headers).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Đăng nhập quản trị"), "{body}");
    }
    // The browser's own choice still wins.
    let (_, _, body) = get_with(
        &app,
        "localhost",
        "/admin/login",
        &[("accept-language", b"en")],
    )
    .await;
    assert!(body.contains("Sign in to the admin"), "{body}");
}

#[tokio::test]
async fn admin_pages_load_while_a_long_write_holds_the_database() {
    // A backup snapshot, an import or a vacuum can hold the one write
    // connection for minutes: signed-in pages must not wait for it.
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    async fn open(app: &TestApp, cookie: &str) -> Reply {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            get_with(app, "localhost", "/admin", &[("cookie", cookie.as_bytes())]),
        )
        .await
        .expect("the page waited for the write connection")
    }
    // Recent session: no write at all. Then a session whose idle timer is
    // due: the reset is skipped after a short wait.
    for due in [false, true] {
        if due {
            sqlx::query(
                "UPDATE sessions SET last_seen_at = \
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-10 minutes')",
            )
            .execute(&app.db.write)
            .await
            .unwrap();
        }
        let held = app.db.write.acquire().await.unwrap();
        let (status, _, body) = open(&app, &cookie).await;
        assert_eq!(status, StatusCode::OK, "due={due}: {body}");
        drop(held);
    }
    // Free again: the due reset is done by the next request.
    let (status, _, _) = open(&app, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let stale: bool = sqlx::query_scalar(
        "SELECT last_seen_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-5 minutes') FROM sessions",
    )
    .fetch_one(&app.db.read)
    .await
    .unwrap();
    assert!(!stale, "the idle timer was not reset");
}

/// The link to the source of the running version (AGPL-3.0 §13), as a page
/// writes it: minijinja escapes `/` as `&#x2f;`.
fn source_href() -> String {
    format!(
        "href=\"{}/tree/v{}\"",
        env!("CARGO_PKG_REPOSITORY"),
        env!("CARGO_PKG_VERSION")
    )
    .replace('/', "&#x2f;")
}

#[tokio::test]
async fn the_sign_in_page_links_the_source() {
    let app = app_with(&[]).await;
    let (status, _, body) = get(&app, "localhost", "/admin/login").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(&source_href()), "{body}");
    assert!(body.contains(">Source code</a>"), "{body}");
}
