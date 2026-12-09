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
