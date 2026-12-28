//! Settings › System › Audit log: rows, filters, paging, who may open it.

mod common;

use common::*;
use featherpost::repo;
use featherpost::services;
use serde_json::json;

const HOST: &str = "localhost";

async fn page(app: &TestApp, cookie: &str, path: &str) -> (u16, String) {
    let (status, _, body) = get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
    (status.as_u16(), body.replace("&#x2f;", "/"))
}

async fn log(
    app: &TestApp,
    user: Option<i64>,
    action: &str,
    target: Option<&str>,
    detail: serde_json::Value,
) {
    repo::audit::insert(&app.db.write, user, action, target, &detail)
        .await
        .unwrap();
}

async fn admin_id(app: &TestApp) -> i64 {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
        .id
}

#[tokio::test]
async fn the_log_says_what_happened_and_links_to_it() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let admin = admin_id(&app).await;
    assert!(
        services::auth::sign_in(&app.db, USERNAME, "wrong password!", None)
            .await
            .is_err()
    );
    log(
        &app,
        Some(admin),
        "theme.install",
        Some("theme:mono@0.4.1"),
        json!({}),
    )
    .await;
    log(
        &app,
        None,
        "cli.password_reset",
        Some(&admin.to_string()),
        json!({}),
    )
    .await;

    let (status, body) = page(&app, &cookie, "/admin/audit").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Audit log"), "{body}");
    // Rows are in the blog's time zone, which the line under the title
    // names: the time column is too narrow for it.
    assert!(body.contains(r#"<span role="columnheader">Time</span>"#));
    assert!(body.contains("Times are in the UTC time zone."), "{body}");
    // The day heading ("Today · …") is covered by the unit test with a
    // fixed clock: here the rows could straddle midnight.
    assert!(body.contains(r#"<h2 class="audit-day-label""#), "{body}");
    assert!(body.contains("Signed in"), "{body}");
    assert!(body.contains("Sign-in failed: wrong password"), "{body}");
    assert!(body.contains(r#"<span class="chip chip-danger">Failed</span>"#));
    assert!(body.contains("Installed the theme mono 0.4.1"));
    assert!(body.contains(r#"<a href="/admin/blog/theme">mono 0.4.1</a>"#));
    // The command line acted on the admin's account.
    assert!(body.contains("Reset a password with fpost"));
    assert!(body.contains("Command line"));
    assert!(body.contains(&format!(r#"<a href="/admin/users/{admin}">Admin</a>"#)));
    // The newest row comes first.
    assert!(body.find("Reset a password").unwrap() < body.find("Installed the theme").unwrap());
    // One page: no pager.
    assert!(!body.contains("audit-pager"));
}

#[tokio::test]
async fn filters_keep_only_matching_rows() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let admin = admin_id(&app).await;
    log(
        &app,
        Some(admin),
        "auth.login_failed",
        None,
        json!({"reason": "wrong_password"}),
    )
    .await;
    log(&app, Some(admin), "media.alt", Some("media:7"), json!({})).await;
    log(&app, None, "cli.password_reset", Some("1"), json!({})).await;

    let (_, body) = page(&app, &cookie, "/admin/audit?kind=failed").await;
    assert!(body.contains("Sign-in failed"));
    assert!(!body.contains("alt text"));
    assert!(
        body.contains(r#"<option value="failed" selected>"#),
        "{body}"
    );
    assert!(body.contains("Clear filters"));

    let (_, body) = page(&app, &cookie, "/admin/audit?kind=media").await;
    assert!(body.contains("Edited an image"), "{body}");
    // A deleted image is named, not linked.
    assert!(body.contains("Image #7 (deleted)"));
    assert!(!body.contains("Sign-in failed"));

    let (_, body) = page(&app, &cookie, "/admin/audit?who=cli").await;
    assert!(body.contains("Reset a password with fpost"));
    assert!(!body.contains("Signed in"));

    let (_, body) = page(&app, &cookie, "/admin/audit?kind=about").await;
    assert!(body.contains("Nothing matches these filters."));
    // Unknown values show everything.
    let (status, body) = page(&app, &cookie, "/admin/audit?kind=nope&who=x&page=0").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Signed in"));
    assert!(!body.contains("Clear filters"));
}

#[tokio::test]
async fn pages_of_fifty_go_older_and_newer() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let admin = admin_id(&app).await;
    for _ in 0..60 {
        log(&app, Some(admin), "media.alt", None, json!({})).await;
    }
    let (_, body) = page(&app, &cookie, "/admin/audit?kind=media").await;
    assert_eq!(
        body.matches(r#"<div class="audit-row" role="row">"#)
            .count(),
        50
    );
    assert!(
        body.contains(r#"href="/admin/audit?kind=media&amp;page=2" rel="next""#),
        "{body}"
    );
    assert!(body.contains(r#"<span class="button" aria-disabled="true">Newer</span>"#));

    let (_, body) = page(&app, &cookie, "/admin/audit?kind=media&page=2").await;
    assert_eq!(
        body.matches(r#"<div class="audit-row" role="row">"#)
            .count(),
        10
    );
    assert!(
        body.contains(r#"href="/admin/audit?kind=media" rel="prev""#),
        "{body}"
    );
    assert!(body.contains(r#"<span class="button" aria-disabled="true">Older</span>"#));

    // Past the end: the last page, which links back to the one before.
    let (_, body) = page(&app, &cookie, "/admin/audit?kind=media&page=99").await;
    assert_eq!(
        body.matches(r#"<div class="audit-row" role="row">"#)
            .count(),
        10
    );
    assert!(
        body.contains(r#"href="/admin/audit?kind=media" rel="prev""#),
        "{body}"
    );
    // A filter with no rows at all stays empty, without a pager.
    let (_, body) = page(&app, &cookie, "/admin/audit?kind=about&page=3").await;
    assert!(body.contains("Nothing matches these filters."));
    assert!(!body.contains("audit-pager"));
}

#[tokio::test]
async fn only_administrators_see_the_log_and_its_links() {
    let app = app_with(&[]).await;
    let admin = signed_in(&app).await;
    let (_, body) = page(&app, &admin, "/admin/audit").await;
    assert!(
        body.contains(r#"<a href="/admin/audit" aria-current="page" class="nav-item">"#),
        "{body}"
    );
    let (_, body) = page(&app, &admin, "/admin/more").await;
    assert!(
        body.contains(r#"<a class="list-item" href="/admin/audit">"#),
        "{body}"
    );
    let (_, body) = page(&app, &admin, "/admin/settings").await;
    assert!(
        body.contains(r#"recorded in the <a href="/admin/audit">audit log</a>."#),
        "{body}"
    );

    let editor = signed_in_as(&app, "editor").await;
    let (status, _) = page(&app, &editor, "/admin/audit").await;
    assert_eq!(status, 404);
    let (_, body) = page(&app, &editor, "/admin/settings").await;
    assert!(body.contains("recorded in the audit log."), "{body}");
    assert!(!body.contains("/admin/audit"));
    let (_, body) = page(&app, &editor, "/admin/more").await;
    assert!(!body.contains("/admin/audit"));
}
