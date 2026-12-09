//! The admin Settings page: the Site section.
mod common;

use common::*;

const HOST: &str = "localhost";

fn form(title: &str, zone: &str) -> String {
    format!("_csrf={CSRF}&title={title}&description=Ghi+ch%C3%BA&language=vi&timezone={zone}")
}

#[tokio::test]
async fn site_settings_form_saves_and_redirects() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = post_form(
        &app,
        HOST,
        "/admin/settings/site",
        &cookie,
        &form("Nh%E1%BA%ADt+k%C3%BD", "Asia%2FHo_Chi_Minh"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(reply.1["location"], "/admin/settings?saved=site");

    let site = featherpost::services::settings::site(&app.db)
        .await
        .unwrap();
    assert_eq!(site.title, "Nhật ký");
    assert_eq!(site.description, "Ghi chú");
    assert_eq!(site.language.code(), "vi");
    assert_eq!(site.timezone_name, "Asia/Ho_Chi_Minh");

    let page = get_with(
        &app,
        HOST,
        "/admin/settings?saved=site",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(page.0, 200);
    assert!(page.2.contains("value=\"Asia"));
    assert!(page.2.contains("Ho_Chi_Minh\""));
    assert!(!page.2.contains("<b>"));
    assert!(page.2.contains("Nhật ký"));
}

#[tokio::test]
async fn site_settings_rejects_bad_zone_with_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = post_form(
        &app,
        HOST,
        "/admin/settings/site",
        &cookie,
        &form("Blog", "Mars%2FBase"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    // What was typed comes back in the form.
    assert!(reply.2.contains("value=\"Mars"));
    assert!(reply.2.contains("Base\""));
    assert!(reply.2.contains("value=\"Blog\""));
    assert!(reply.2.contains(">Ghi chú</textarea>"));
    assert!(
        reply.2.contains("<option value=\"vi\" selected>"),
        "{}",
        reply.2
    );
    assert!(reply.2.contains("role=\"alert\""));
    let site = featherpost::services::settings::site(&app.db)
        .await
        .unwrap();
    assert_eq!(site.title, "Featherpost");
}
