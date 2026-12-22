//! Blog › Blog info and Blog › Logo, icon and cover (their forms still post to
//! `/admin/settings/…`), and the Settings sections.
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
    assert_eq!(reply.1["location"], "/admin/blog/info?saved=site");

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
        "/admin/blog/info?saved=site",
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

// ---- Logo and page icon ----

async fn logo_page(app: &TestApp, cookie: &str, query: &str) -> String {
    let (status, _, body) = get_with(
        app,
        HOST,
        &format!("/admin/blog/logo{query}"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, 200);
    body
}

#[tokio::test]
async fn upload_logo_saves_and_redirects() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, headers, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "ghi-chep.png",
        &png(200, 50),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(headers["location"], "/admin/blog/logo?saved=logo");
    let page = logo_page(&app, &cookie, "?saved=logo").await;
    assert!(page.contains("Logo changed. The blog shows it now."));
    // A logo notice stays at the top of the section.
    let notice = page.find("Logo changed.").unwrap();
    assert!(notice < page.find(r#"id="logo""#).unwrap());
    assert!(page.contains(r#"src="/site-image/logo-"#), "{page}");
    assert!(page.contains("ghi-chep.png"));
    assert!(page.contains("200 × 50"));
    assert!(page.contains(r#"aria-label="Remove logo""#));
    assert!(page.contains("Change image"));
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'settings.logo'")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn upload_without_csrf_is_403() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for csrf in [None, Some("wrong-token")] {
        let (status, _, _) = post_multipart(
            &app,
            HOST,
            "/admin/settings/logo",
            &cookie,
            csrf,
            "a.png",
            &png(200, 50),
        )
        .await;
        assert_eq!(status, 403, "{csrf:?}");
    }
    assert!(
        featherpost::services::site_images::branding(&app.db)
            .await
            .unwrap()
            .logo
            .is_none()
    );
}

#[tokio::test]
async fn upload_svg_is_422_with_message() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "logo.svg",
        svg,
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains("Could not change the logo:"), "{body}");
    assert!(
        body.contains("“logo.svg” is not a PNG, JPG or WebP image."),
        "{body}"
    );
    assert!(
        featherpost::services::site_images::branding(&app.db)
            .await
            .unwrap()
            .logo
            .is_none()
    );
}

#[tokio::test]
async fn upload_over_2mb_is_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let mut big = png(200, 50);
    big.resize(2 * 1024 * 1024 + 10, 0);
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "big.png",
        &big,
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("“big.png” is larger than 2 MB."), "{body}");
    let mut huge = png(200, 50);
    huge.resize(5 * 1024 * 1024, 0);
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "huge.png",
        &huge,
    )
    .await;
    // Well past 2 MB the rest of the body is read and dropped, so the
    // answer still names the file (and the browser gets it, not a reset).
    assert_eq!(status, 422);
    assert!(body.contains("“huge.png” is larger than 2 MB."), "{body}");
}

#[tokio::test]
async fn icon_not_square_is_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/icon",
        &cookie,
        Some(CSRF),
        "wide.png",
        &png(800, 600),
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains("Could not change the page icon:"), "{body}");
    assert!(
        body.contains("“wide.png” is 800 × 600; the icon must be square."),
        "{body}"
    );
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/icon",
        &cookie,
        Some(CSRF),
        "tiny.png",
        &png(64, 64),
    )
    .await;
    assert_eq!(status, 422);
    assert!(
        body.contains("“tiny.png” is 64 × 64; the icon must be at least 180 × 180."),
        "{body}"
    );
}

#[tokio::test]
async fn upload_without_a_file_is_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "",
        b"",
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains("Choose an image first."), "{body}");
}

#[tokio::test]
async fn remove_logo_and_icon() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "l.png",
        &png(200, 50),
    )
    .await;
    post_multipart(
        &app,
        HOST,
        "/admin/settings/icon",
        &cookie,
        Some(CSRF),
        "i.png",
        &png(512, 512),
    )
    .await;
    let page = logo_page(&app, &cookie, "").await;
    assert!(page.contains(r#"aria-label="Remove own icon""#));
    assert!(page.contains(r#"src="/site-image/icon-"#));
    let (status, headers, _) = post_form(
        &app,
        HOST,
        "/admin/settings/logo/remove",
        &cookie,
        &format!("_csrf={CSRF}"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(headers["location"], "/admin/blog/logo?saved=logo_removed");
    let (status, headers, _) = post_form(
        &app,
        HOST,
        "/admin/settings/icon/remove",
        &cookie,
        &format!("_csrf={CSRF}"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(headers["location"], "/admin/blog/logo?saved=icon_removed");
    let page = logo_page(&app, &cookie, "?saved=icon_removed").await;
    assert!(page.contains("Own icon removed. The blog uses the default icon."));
    assert!(!page.contains("/site-image/"));
    assert!(page.contains("Upload image"));
    assert!(page.contains("Default Featherpost icon"));
    // A remove without the token changes nothing and is refused.
    let (status, _, _) = post_form(
        &app,
        HOST,
        "/admin/settings/logo/remove",
        &cookie,
        "",
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn logo_change_clears_cached_pages() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    get(&app, HOST, "/").await;
    let (_, _, home) = get(&app, HOST, "/").await;
    assert!(!home.contains("site-logo"));
    post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "l.png",
        &png(200, 50),
    )
    .await;
    let (_, _, home) = get(&app, HOST, "/").await;
    assert!(home.contains("site-logo"), "{home}");
}

#[tokio::test]
async fn logo_section_without_images() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let page = logo_page(&app, &cookie, "").await;
    assert!(page.contains("No logo"));
    assert!(page.contains("Upload image"));
    assert!(page.contains("Default Featherpost icon"));
    assert!(page.contains("Upload own icon"));
    assert!(page.contains(r#"enctype="multipart/form-data""#));
    assert!(page.contains(r#"accept="image/png,image/jpeg,image/webp""#));
    assert!(page.contains(r#"accept="image/png,image/jpeg,image/webp,image/x-icon""#));
    assert!(!page.contains("Remove logo"));
}

#[tokio::test]
async fn upload_cover_shows_it_with_the_position_picker() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let page = logo_page(&app, &cookie, "").await;
    assert!(page.contains("No cover"), "{page}");
    assert!(page.contains(r#"action="/admin/settings/cover""#));
    assert!(page.contains(r#"data-max-bytes="5242880""#));
    assert!(!page.contains("/admin/settings/cover/position"));

    let (status, headers, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/cover",
        &cookie,
        Some(CSRF),
        "doi-thong.png",
        &png(2400, 1200),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(headers["location"], "/admin/blog/logo?saved=cover#cover");
    let page = logo_page(&app, &cookie, "?saved=cover").await;
    assert!(page.contains("Cover changed. The front page shows it now."));
    assert!(page.contains(r#"src="/site-image/cover-"#), "{page}");
    assert!(page.contains("doi-thong.png"));
    assert!(page.contains("2400 × 1200"));
    assert!(page.contains(r#"aria-label="Remove cover""#));
    assert!(page.contains(r#"action="/admin/settings/cover/position""#));
    assert!(
        page.contains(
            r#"<input type="radio" name="position" value="center" data-auto-submit checked>"#
        ),
        "{page}"
    );
    assert!(page.contains("Preview on a computer"));
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'settings.cover'")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn cover_position_saves_and_refuses_unknown_values() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, headers, _) = post_form(
        &app,
        HOST,
        "/admin/settings/cover/position",
        &cookie,
        &format!("_csrf={CSRF}&position=top"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        "/admin/blog/logo?saved=cover_position#cover"
    );
    let saved = featherpost::services::site_images::cover_position(&app.db)
        .await
        .unwrap();
    assert_eq!(saved.as_str(), "top");
    let (status, _, _) = post_form(
        &app,
        HOST,
        "/admin/settings/cover/position",
        &cookie,
        &format!("_csrf={CSRF}&position=left"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 400);
    let (status, _, _) = post_form(
        &app,
        HOST,
        "/admin/settings/cover/position",
        &cookie,
        "position=bottom",
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 403);
    let saved = featherpost::services::site_images::cover_position(&app.db)
        .await
        .unwrap();
    assert_eq!(saved.as_str(), "top");
}

#[tokio::test]
async fn cover_refusals_name_the_reason() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for (name, bytes, message) in [
        (
            "narrow.png",
            png(1000, 400),
            "“narrow.png” is 1000 × 400; the cover must be at least 1200 px wide and at most 8192 px a side.",
        ),
        (
            "tall.png",
            png(1600, 2000),
            "“tall.png” is 1600 × 2000; the cover must be landscape (wider than tall).",
        ),
    ] {
        let (status, _, body) = post_multipart(
            &app,
            HOST,
            "/admin/settings/cover",
            &cookie,
            Some(CSRF),
            name,
            &bytes,
        )
        .await;
        assert_eq!(status, 422, "{name}");
        assert!(body.contains("Could not change the cover:"), "{body}");
        assert!(body.contains(message), "{body}");
    }
    // Up to 5 MB is read; more is refused with the cover's own limit.
    let mut big = png(2400, 1200);
    big.resize(5 * 1024 * 1024 + 10, 0);
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/cover",
        &cookie,
        Some(CSRF),
        "big.png",
        &big,
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("“big.png” is larger than 5 MB."), "{body}");
    let mut fits = png(2400, 1200);
    fits.resize(3 * 1024 * 1024, 0);
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/cover",
        &cookie,
        Some(CSRF),
        "fits.png",
        &fits,
    )
    .await;
    assert_eq!(status, 303, "{body}");
}

#[tokio::test]
async fn remove_cover() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    post_multipart(
        &app,
        HOST,
        "/admin/settings/cover",
        &cookie,
        Some(CSRF),
        "c.png",
        &png(2400, 1200),
    )
    .await;
    get(&app, HOST, "/").await;
    let (status, headers, _) = post_form(
        &app,
        HOST,
        "/admin/settings/cover/remove",
        &cookie,
        &format!("_csrf={CSRF}"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        "/admin/blog/logo?saved=cover_removed#cover"
    );
    let page = logo_page(&app, &cookie, "?saved=cover_removed").await;
    assert!(page.contains("Cover removed. The front page has no image at the top."));
    // The page lands on #cover, so the cover notice sits there, not at the top.
    let notice = page.find("Cover removed.").unwrap();
    assert!(notice > page.find(r#"id="cover""#).unwrap());
    assert_eq!(page.matches(r#"class="notice""#).count(), 1);
    assert!(page.contains("No cover"));
    // The remove cleared the cached front page.
    let (_, _, home) = get(&app, HOST, "/").await;
    assert!(!home.contains("site-cover"), "{home}");
}

// ---- Settings: one section at a time ----

async fn page_at(app: &TestApp, cookie: &str, path: &str) -> (u16, String) {
    let (status, _, body) = get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
    (status.as_u16(), body)
}

#[tokio::test]
async fn settings_index_lists_its_sections_and_shows_the_account() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page_at(&app, &cookie, "/admin/settings").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#"data-index="true""#));
    assert!(body.contains(r#"class="section-nav""#));
    assert!(body.contains(r#"href="/admin/settings/account" aria-current="page""#));
    assert!(body.contains(r#"href="/admin/settings/appearance""#));
    // The phone list: both sections with their summaries.
    assert!(body.contains("Account &amp; sign-in"));
    assert!(body.contains("Admin appearance"));
    assert!(body.contains(&format!("@{USERNAME}")));
    assert!(body.contains("Same as the browser · System"), "{body}");
    // Only the account section is shown, and no Site form at all.
    assert!(body.contains(r#"action="/admin/settings/password""#));
    assert!(!body.contains(r#"action="/admin/settings/preferences""#));
    assert!(!body.contains(r#"action="/admin/settings/site""#));
    assert!(!body.contains(r#"action="/admin/settings/logo""#));
}

#[tokio::test]
async fn settings_sections_show_only_themselves() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page_at(&app, &cookie, "/admin/settings/appearance").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#"data-index="false""#));
    assert!(body.contains(r#"href="/admin/settings/appearance" aria-current="page""#));
    assert!(body.contains(r#"action="/admin/settings/preferences""#));
    assert!(!body.contains(r#"action="/admin/settings/password""#));
    assert!(!body.contains(r#"action="/admin/settings/site""#));
    // The phone header: back to the index.
    assert!(body.contains(r#"class="section-back" href="/admin/settings""#));
    assert!(body.contains(r#"aria-label="Back to Settings""#));

    let (status, body) = page_at(&app, &cookie, "/admin/settings/account").await;
    assert_eq!(status, 200);
    assert!(body.contains(r#"action="/admin/settings/password""#));
    assert!(!body.contains(r#"action="/admin/settings/preferences""#));

    let (status, _) = page_at(&app, &cookie, "/admin/settings/nope").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn old_settings_addresses_land_on_their_section() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for (path, to) in [
        ("/admin/settings/site", "/admin/blog/info"),
        ("/admin/settings/logo", "/admin/blog/logo"),
        ("/admin/settings/icon", "/admin/blog/logo"),
        ("/admin/settings/username", "/admin/settings/account"),
        ("/admin/settings/password", "/admin/settings/account"),
        ("/admin/settings/sessions", "/admin/settings/account"),
        ("/admin/settings/preferences", "/admin/settings/appearance"),
    ] {
        let (status, headers, _) =
            get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(status, 303, "{path}");
        assert_eq!(headers["location"], to, "{path}");
    }
}

#[tokio::test]
async fn preferences_error_shows_the_appearance_section() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = post_form(
        &app,
        HOST,
        "/admin/settings/preferences",
        &cookie,
        &format!("_csrf={CSRF}&locale=xx&color_mode=light"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert!(reply.2.contains(r#"action="/admin/settings/preferences""#));
    assert!(!reply.2.contains(r#"action="/admin/settings/password""#));
    assert!(reply.2.contains(r#"data-index="false""#));
}

// --- Settings › Alerts --------------------------------------------------

mod alerts {
    use super::*;
    use featherpost::services::notifications;
    use featherpost::services::senders::{BoxFuture, Senders};
    use std::sync::Arc;

    /// Senders configured for both channels; Telegram fails with `fail`.
    /// With `meet`, each send waits (at most 5 s) until the other one has
    /// started too, and fails with "not at the same time" otherwise.
    struct Fake {
        fail: Option<String>,
        meet: Option<Arc<tokio::sync::Barrier>>,
    }

    impl Fake {
        async fn meet(&self) -> Result<(), String> {
            match &self.meet {
                Some(barrier) => {
                    tokio::time::timeout(std::time::Duration::from_secs(5), barrier.wait())
                        .await
                        .map(|_| ())
                        .map_err(|_| "not at the same time".to_string())
                }
                None => Ok(()),
            }
        }
    }

    impl Senders for Fake {
        fn email_configured(&self) -> bool {
            true
        }
        fn telegram_configured(&self) -> bool {
            true
        }
        fn send_email<'a>(
            &'a self,
            _to: &'a [String],
            _subject: &'a str,
            _body: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(self.meet())
        }
        fn send_telegram<'a>(
            &'a self,
            _chat: &'a str,
            _thread: Option<&'a str>,
            _text: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            let fail = self.fail.clone();
            Box::pin(async move {
                self.meet().await?;
                fail.map_or(Ok(()), Err)
            })
        }
        fn latest_release(
            &self,
        ) -> BoxFuture<'_, Result<featherpost::services::updates::Release, String>> {
            Box::pin(async { Err("not in this test".to_string()) })
        }
    }

    fn with_fake(app: &mut TestApp, fake: Fake) {
        app.state.senders = Arc::new(fake);
        app.router = featherpost::app::router(app.state.clone());
    }

    fn form(email_on: bool, to: &str, tg_on: bool, chat: &str, thread: &str) -> String {
        let mut body = format!("_csrf={CSRF}");
        if email_on {
            body.push_str("&email_enabled=on");
        }
        body.push_str(&format!("&email_to={}", urlencoding(to)));
        if tg_on {
            body.push_str("&telegram_enabled=on");
        }
        body.push_str(&format!(
            "&telegram_chat={}&telegram_thread={}",
            urlencoding(chat),
            urlencoding(thread)
        ));
        body
    }

    fn urlencoding(s: &str) -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    async fn save(app: &TestApp, cookie: &str, body: &str) -> Reply {
        post_form(
            app,
            HOST,
            "/admin/settings/alerts",
            cookie,
            body,
            Some("http://localhost"),
        )
        .await
    }

    async fn audits(app: &TestApp, action: &str) -> Vec<serde_json::Value> {
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = ? ORDER BY id")
                .bind(action)
                .fetch_all(&app.db.read)
                .await
                .unwrap();
        rows.iter()
            .map(|r| serde_json::from_str(r).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn saves_and_audits_counts_not_addresses() {
        let mut app = app_with(&[]).await;
        with_fake(
            &mut app,
            Fake {
                fail: None,
                meet: None,
            },
        );
        let cookie = signed_in(&app).await;
        let reply = save(
            &app,
            &cookie,
            &form(
                true,
                "a@example.com, b@example.com",
                true,
                "@my_channel",
                "42",
            ),
        )
        .await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        assert_eq!(reply.1["location"], "/admin/settings/alerts?saved=alerts");
        let stored = notifications::alert_settings(&app.db).await.unwrap();
        assert!(stored.email_enabled && stored.telegram_enabled);
        assert_eq!(stored.email_to, ["a@example.com", "b@example.com"]);
        assert_eq!(stored.telegram_chat, "@my_channel");
        assert_eq!(stored.telegram_thread, "42");

        let audit = audits(&app, "settings.alerts").await;
        assert_eq!(audit.len(), 1);
        let detail = &audit[0];
        assert_eq!(detail["email_count"], 2);
        assert_eq!(detail["telegram_chat"], "@my_channel");
        assert!(!detail.to_string().contains("example.com"), "{detail}");
        let changed = detail["changed"].as_array().unwrap();
        assert!(changed.iter().any(|c| c == "email_to"), "{detail}");

        let reply = save(&app, &cookie, &form(false, "", true, "-1001234567890", "")).await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        let page = get_with(
            &app,
            HOST,
            "/admin/settings/alerts?saved=alerts",
            &[("cookie", cookie.as_bytes())],
        )
        .await;
        assert_eq!(page.0, 200);
        assert!(page.2.contains("-1001234567890"));
        assert!(page.2.contains("role=\"status\""));
    }

    #[tokio::test]
    async fn a_channel_without_its_sender_cannot_be_switched_on() {
        // No SMTP and no bot in the test app.
        let app = app_with(&[]).await;
        let cookie = signed_in(&app).await;
        let reply = save(
            &app,
            &cookie,
            &form(true, "a@example.com", true, "@my_channel", ""),
        )
        .await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        let stored = notifications::alert_settings(&app.db).await.unwrap();
        assert!(!stored.email_enabled && !stored.telegram_enabled);
        // The addresses are kept for when the sender is set up.
        assert_eq!(stored.email_to, ["a@example.com"]);
        let page = get_with(
            &app,
            HOST,
            "/admin/settings/alerts",
            &[("cookie", cookie.as_bytes())],
        )
        .await;
        assert!(
            !page
                .2
                .contains(r#"name="email_enabled" value="on" checked"#)
        );
        assert!(!page.2.contains(r#"type="hidden" name="email_enabled""#));
    }

    #[tokio::test]
    async fn refuses_bad_values_and_stores_nothing() {
        let app = app_with(&[]).await;
        let cookie = signed_in(&app).await;
        let eleven: Vec<String> = (0..11).map(|i| format!("u{i}@example.com")).collect();
        let cases = [
            (
                form(true, &eleven.join(","), false, "", ""),
                "error.alert_email_count",
            ),
            (form(true, "a b@c.d", false, "", ""), "error.alert_email"),
            (form(false, "", true, "@ab", ""), "error.alert_chat"),
            (
                form(false, "", true, "-100123", "12a"),
                "error.alert_thread",
            ),
        ];
        for (body, key) in cases {
            let reply = save(&app, &cookie, &body).await;
            assert_eq!(reply.0, 422, "{key}: {}", reply.2);
            let text =
                featherpost::render::i18n::translate(featherpost::render::i18n::Locale::En, key)
                    .unwrap();
            assert!(
                reply.2.contains(&text.replace('\'', "&#x27;")),
                "{key}: {}",
                reply.2
            );
        }
        // What was typed comes back.
        let reply = save(&app, &cookie, &form(false, "", true, "@ab", "")).await;
        assert!(reply.2.contains("value=\"@ab\""), "{}", reply.2);
        assert_eq!(
            notifications::alert_settings(&app.db).await.unwrap(),
            notifications::AlertSettings::default()
        );
        assert!(audits(&app, "settings.alerts").await.is_empty());
    }

    #[tokio::test]
    async fn unconfigured_channels_are_disabled_with_a_hint() {
        let app = app_with(&[]).await;
        let page = get_signed_in(&app, HOST, "/admin/settings/alerts", &[]).await;
        assert_eq!(page.0, 200);
        let html = &page.2;
        let email = html
            .split("name=\"email_enabled\"")
            .nth(1)
            .unwrap()
            .split('>')
            .next()
            .unwrap();
        assert!(email.contains("disabled"), "{email}");
        // What is missing, in plain words: no variable names on screen.
        assert!(html.contains("No mail server set up"), "{html}");
        assert!(html.contains("No Telegram bot set up"), "{html}");
        assert!(
            !html.contains("SMTP_URL") && !html.contains("TELEGRAM_BOT_TOKEN"),
            "{html}"
        );
        assert!(html.contains("80"), "{html}");
        assert!(!html.contains("style="), "inline style");
        // The section is in the menu and the phone list.
        assert!(html.contains("href=\"/admin/settings/alerts\""), "{html}");
    }

    #[tokio::test]
    async fn test_send_shows_results_without_secrets_and_is_rate_limited() {
        let mut app = app_with(&[("TELEGRAM_BOT_TOKEN", "123456:SECRET-token")]).await;
        with_fake(
            &mut app,
            Fake {
                fail: Some("chat not found".into()),
                meet: None,
            },
        );
        let cookie = signed_in(&app).await;
        let reply = save(
            &app,
            &cookie,
            &form(true, "a@example.com", true, "-1001234567890", ""),
        )
        .await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        let test = format!("_csrf={CSRF}");
        // A Vietnamese admin.
        let vi = [("accept-language", b"vi".as_slice())];
        let mut headers: Vec<(&str, &[u8])> = vec![
            ("content-type", b"application/x-www-form-urlencoded"),
            ("cookie", cookie.as_bytes()),
            ("origin", b"http://localhost"),
        ];
        headers.extend_from_slice(&vi);
        let reply = send(
            &app,
            axum::http::Method::POST,
            HOST,
            "/admin/settings/alerts/test",
            &headers,
            &test,
            None,
        )
        .await;
        assert_eq!(reply.0, 200, "{}", reply.2);
        assert!(reply.2.contains("Đã gửi email"), "{}", reply.2);
        assert!(
            reply.2.contains("Telegram lỗi: chat not found"),
            "{}",
            reply.2
        );
        assert!(!reply.2.contains("SECRET"), "{}", reply.2);
        let audit = audits(&app, "alerts.test").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["results"]["email"]["ok"], true);
        assert_eq!(audit[0]["results"]["telegram"]["ok"], false);

        let again = send(
            &app,
            axum::http::Method::POST,
            HOST,
            "/admin/settings/alerts/test",
            &headers,
            &test,
            None,
        )
        .await;
        assert_eq!(again.0, 429, "{}", again.2);
        assert!(again.2.contains("Thử lại sau 30 giây"), "{}", again.2);
        assert_eq!(audits(&app, "alerts.test").await.len(), 1);
    }

    #[tokio::test]
    async fn test_send_uses_both_channels_at_the_same_time() {
        let mut app = app_with(&[("TELEGRAM_BOT_TOKEN", "123456:SECRET-token")]).await;
        with_fake(
            &mut app,
            Fake {
                fail: None,
                meet: Some(Arc::new(tokio::sync::Barrier::new(2))),
            },
        );
        let cookie = signed_in(&app).await;
        let reply = save(
            &app,
            &cookie,
            &form(true, "a@example.com", true, "-1001234567890", ""),
        )
        .await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        let reply = post_form(
            &app,
            HOST,
            "/admin/settings/alerts/test",
            &cookie,
            &format!("_csrf={CSRF}"),
            Some("http://localhost"),
        )
        .await;
        assert_eq!(reply.0, 200, "{}", reply.2);
        // Sent one after the other, each would wait for the other in vain.
        let audit = audits(&app, "alerts.test").await;
        assert_eq!(audit[0]["results"]["email"]["ok"], true, "{audit:?}");
        assert_eq!(audit[0]["results"]["telegram"]["ok"], true, "{audit:?}");
    }
}

// --- Settings › System --------------------------------------------------

mod system {
    use super::*;

    async fn audits(app: &TestApp) -> Vec<serde_json::Value> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT detail FROM audit_log WHERE action = 'settings.system' ORDER BY id",
        )
        .fetch_all(&app.db.read)
        .await
        .unwrap();
        rows.iter()
            .map(|r| serde_json::from_str(r).unwrap())
            .collect()
    }

    async fn update_check(app: &TestApp) -> Option<bool> {
        featherpost::repo::settings::get(&app.db.read, "update_check")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn shows_the_facts_without_variable_names() {
        let app = split_app().await;
        let cookie = signed_in(&app).await;
        let (status, _, body) = get_with(
            &app,
            "admin.example.com",
            "/admin/settings/system",
            &[("cookie", cookie.as_bytes())],
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains(env!("CARGO_PKG_VERSION")), "{body}");
        assert!(body.contains("Data folder"), "{body}");
        // The source of the running version (AGPL-3.0 §13).
        let source = format!(
            "{}/tree/v{}",
            env!("CARGO_PKG_REPOSITORY"),
            env!("CARGO_PKG_VERSION")
        )
        .replace('/', "&#x2f;");
        assert!(body.contains(&format!("href=\"{source}\"")), "{body}");
        assert!(body.contains("Source code"), "{body}");
        // The page escapes `/` as `&#x2f;`.
        let dir = data_dir(&app).to_string_lossy().replace('/', "&#x2f;");
        assert!(body.contains(&format!("<dd>{dir}</dd>")), "{body}");
        for value in ["Domain mode", "blog.example.com", "pages.example.com"] {
            assert!(body.contains(value), "{value}: {body}");
        }
        // Labels and values only: the variable names stay in the install guide.
        for name in [
            "DEPLOY_MODE",
            "PUBLIC_HOST",
            "ADMIN_HOST",
            "PAGES_HOST",
            "DATA_DIR",
        ] {
            assert!(!body.contains(name), "{name}: {body}");
        }
        // The language follows the browser here: English.
        assert!(body.contains("Not checked for new versions"), "{body}");
        assert!(body.contains(r#"action="/admin/settings/system""#));
        assert!(!body.contains(r#"name="update_check" value="on" checked"#));
    }

    #[tokio::test]
    async fn local_mode_lists_no_hosts() {
        let app = app_with(&[]).await;
        let cookie = signed_in(&app).await;
        let (status, _, body) = get_with(
            &app,
            HOST,
            "/admin/settings/system",
            &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("Thư mục dữ liệu"), "{body}");
        assert!(!body.contains("pages.example.com"), "{body}");
        assert!(body.contains("Chưa kiểm tra bản mới"), "{body}");
        // The phone list sums it up with the version.
        let (_, index) = page_at(&app, &cookie, "/admin/settings").await;
        assert!(
            index.contains(&format!("{} · local", env!("CARGO_PKG_VERSION"))),
            "{index}"
        );
    }

    #[tokio::test]
    async fn the_switch_saves_and_is_audited() {
        let app = app_with(&[]).await;
        let cookie = signed_in(&app).await;
        assert_eq!(update_check(&app).await, None);
        let reply = post_form(
            &app,
            HOST,
            "/admin/settings/system",
            &cookie,
            &format!("_csrf={CSRF}&update_check=on"),
            Some("http://localhost"),
        )
        .await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        assert_eq!(reply.1["location"], "/admin/settings/system?saved=system");
        assert_eq!(update_check(&app).await, Some(true));
        let (_, body) = page_at(&app, &cookie, "/admin/settings/system?saved=system").await;
        assert!(
            body.contains(r#"name="update_check" value="on" checked"#),
            "{body}"
        );

        let reply = post_form(
            &app,
            HOST,
            "/admin/settings/system",
            &cookie,
            &format!("_csrf={CSRF}"),
            Some("http://localhost"),
        )
        .await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        assert_eq!(update_check(&app).await, Some(false));
        let audit = audits(&app).await;
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[0]["update_check"], true);
        assert_eq!(audit[1]["update_check"], false);
    }

    #[tokio::test]
    async fn the_switch_needs_the_csrf_token() {
        let app = app_with(&[]).await;
        let cookie = signed_in(&app).await;
        let reply = post_form(
            &app,
            HOST,
            "/admin/settings/system",
            &cookie,
            "update_check=on",
            Some("http://localhost"),
        )
        .await;
        assert_eq!(reply.0, 403);
        assert_eq!(update_check(&app).await, None);
    }
}

#[tokio::test]
async fn editor_cannot_open_admin_only_pages() {
    let app = app_with(&[]).await;
    for role in ["editor", "author"] {
        let cookie = signed_in_as(&app, role).await;
        for path in [
            "/admin/blog",
            "/admin/storage",
            "/admin/settings/alerts",
            "/admin/settings/system",
            "/admin/settings/backup",
            "/admin/export",
        ] {
            let (status, _, _) = get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
            assert_eq!(status, 404, "{role} {path}");
        }
        for path in ["/admin/settings/account", "/admin/settings"] {
            let (status, _, _) = get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
            assert_eq!(status, 200, "{role} {path}");
        }
    }
}

#[tokio::test]
async fn editor_cannot_post_admin_only_forms() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "editor").await;
    let body = format!("_csrf={CSRF}");
    for path in [
        "/admin/settings/system",
        "/admin/themes/paper@1.0.0/activate",
        "/admin/storage/largest",
        "/admin/settings/backup/drive/disconnect",
        "/admin/settings/cover/position",
        "/admin/settings/cover/remove",
    ] {
        let (status, _, _) = post_form_from(&app, HOST, path, &cookie, &body, &[], None).await;
        assert_eq!(status, 404, "{path}");
    }
}

/// The ids of the sections the Settings page lists (desktop menu).
fn settings_sections(body: &str) -> Vec<String> {
    let mut ids: Vec<String> = body
        .split("href=\"/admin/settings/")
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap().to_string())
        .collect();
    ids.dedup();
    ids.sort();
    ids.dedup();
    ids
}

#[tokio::test]
async fn author_settings_has_account_and_appearance_only() {
    let app = app_with(&[]).await;
    for role in ["author", "editor"] {
        let cookie = signed_in_as(&app, role).await;
        let (status, _, body) = get_with(
            &app,
            HOST,
            "/admin/settings",
            &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            settings_sections(&body),
            ["account", "appearance"],
            "{role}"
        );
        // The account's own Google block is there; Backup's Drive is not.
        assert!(!body.contains("Google Drive"), "{role}: {body}");
        assert!(body.contains("Tài khoản của riêng bạn."), "{role}");
        assert!(!body.contains("Thành viên."), "{role}: {body}");
    }
    // Administrators keep every section.
    let cookie = signed_in(&app).await;
    let (_, _, body) = get_with(
        &app,
        HOST,
        "/admin/settings",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(
        settings_sections(&body),
        ["account", "alerts", "appearance", "backup", "system"]
    );
}

#[tokio::test]
async fn author_account_section_renders() {
    let app = app_with(&[]).await;
    for role in ["author", "editor"] {
        let cookie = signed_in_as(&app, role).await;
        let (status, _, body) = get_with(
            &app,
            HOST,
            "/admin/settings/account",
            &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
        )
        .await;
        assert_eq!(status, 200, "{role}: {body}");
        assert!(body.contains("id=\"account\""), "{role}: {body}");
        assert!(
            body.contains("action=\"/admin/settings/password\""),
            "{role}"
        );
        // Nothing from the admin-only sections reaches the page.
        assert!(!body.contains("featherpost restore"), "{role}");
        assert!(!body.contains("PUBLIC_HOST"), "{role}");
    }
}

#[tokio::test]
async fn account_description_mentions_members_only_for_admins() {
    let app = app_with(&[]).await;
    for (role, sees_members) in [("admin", true), ("editor", false), ("author", false)] {
        let cookie = if role == "admin" {
            signed_in(&app).await
        } else {
            signed_in_as(&app, role).await
        };
        let (status, _, body) = get_with(
            &app,
            HOST,
            "/admin/settings/account",
            &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
        )
        .await;
        assert_eq!(status, 200, "{role}: {body}");
        assert!(body.contains("Tài khoản của riêng bạn."), "{role}");
        assert_eq!(
            body.contains("Thêm người viết ở mục Thành viên"),
            sees_members,
            "{role}"
        );
    }
}

/// Settings › Account as `cookie` on `host`, in Vietnamese.
async fn account_page(app: &TestApp, host: &str, cookie: &str) -> String {
    let (status, headers, body) = get_with(
        app,
        host,
        "/admin/settings/account",
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert_eq!(status, 200, "{headers:?} {body}");
    body
}

const GOOGLE_VARS: [(&str, &str); 2] = [
    ("GOOGLE_CLIENT_ID", "cid.apps.googleusercontent.com"),
    ("GOOGLE_CLIENT_SECRET", "client-secret-value"),
];

#[tokio::test]
async fn account_google_block_links_and_unlinks() {
    let app = app_with(&GOOGLE_VARS).await;
    let cookie = signed_in_as(&app, "author").await;
    let body = account_page(&app, HOST, &cookie).await;
    assert!(
        body.contains("Đăng nhập bằng Google: chưa liên kết."),
        "{body}"
    );
    assert!(
        body.contains("action=\"/admin/settings/account/google/link\""),
        "{body}"
    );
    assert!(body.contains("Liên kết Google</button>"), "{body}");

    let user = featherpost::repo::users::find_by_username(&app.db.read, "author@example.com")
        .await
        .unwrap()
        .unwrap();
    featherpost::repo::user_identities::insert(
        &app.db.write,
        user.id,
        "google",
        "sub-a",
        "lan@gmail.com",
    )
    .await
    .unwrap();
    let body = account_page(&app, HOST, &cookie).await;
    assert!(body.contains("Đã liên kết: lan@gmail.com"), "{body}");
    assert!(
        body.contains("action=\"/admin/settings/account/google/unlink\""),
        "{body}"
    );
    assert!(body.contains(">Gỡ liên kết</button>"), "{body}");
    assert!(!body.contains("Liên kết Google</button>"), "{body}");
}

#[tokio::test]
async fn unlink_says_unlinked_only_when_a_link_was_removed() {
    let app = app_with(&GOOGLE_VARS).await;
    let cookie = signed_in_as(&app, "author").await;
    let path = "/admin/settings/account/google/unlink";
    let body = format!(
        "_csrf={CSRF}&current_password={}",
        PASSWORD.replace(' ', "+")
    );
    let origin = Some("http://localhost");
    // Nothing linked: back to the page, no "unlinked" message.
    let reply = post_form(&app, HOST, path, &cookie, &body, origin).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(reply.1["location"], "/admin/settings/account");

    let user = featherpost::repo::users::find_by_username(&app.db.read, "author@example.com")
        .await
        .unwrap()
        .unwrap();
    featherpost::repo::user_identities::insert(
        &app.db.write,
        user.id,
        "google",
        "sub-a",
        "lan@gmail.com",
    )
    .await
    .unwrap();
    let reply = post_form(&app, HOST, path, &cookie, &body, origin).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/account?saved=google_unlinked"
    );
}

#[tokio::test]
async fn account_google_block_says_why_it_is_not_available() {
    // No client: administrators get the setup hint, others are sent to them.
    let app = app_with(&[]).await;
    let author = signed_in_as(&app, "author").await;
    let admin = signed_in(&app).await;
    let body = account_page(&app, HOST, &admin).await;
    assert!(body.contains("Chưa cấu hình Google"), "{body}");
    assert!(body.contains("Đặt mã client Google khi cài"), "{body}");
    assert!(!body.contains("GOOGLE_CLIENT_ID"), "{body}");
    assert!(
        !body.contains("/admin/settings/account/google/link"),
        "{body}"
    );
    let body = account_page(&app, HOST, &author).await;
    assert!(body.contains("Liên hệ quản trị viên"), "{body}");
    assert!(!body.contains("GOOGLE_CLIENT_ID"), "{body}");
    assert!(
        !body.contains("/admin/settings/account/google/link"),
        "{body}"
    );

    // Local mode opened on a host that is not loopback: Google needs https.
    let app = app_with(&GOOGLE_VARS).await;
    let author = signed_in_as(&app, "author").await;
    let admin = signed_in(&app).await;
    let body = account_page(&app, "192.168.1.5:3000", &admin).await;
    assert!(body.contains("Đăng nhập Google cần https"), "{body}");
    assert!(
        !body.contains("/admin/settings/account/google/link"),
        "{body}"
    );
    let body = account_page(&app, "192.168.1.5:3000", &author).await;
    assert!(body.contains("Liên hệ quản trị viên"), "{body}");
}

/// The site reset: the card on Settings › System and its confirm page.
mod site_reset {
    use super::*;

    const S3: [(&str, &str); 4] = [
        ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
        ("BACKUP_S3_BUCKET", "b"),
        ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
        ("BACKUP_S3_SECRET_KEY", "secret-key"),
    ];

    async fn vi_page(app: &TestApp, cookie: &str, path: &str) -> (u16, String) {
        let (status, _, body) = get_with(
            app,
            HOST,
            path,
            &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
        )
        .await;
        (status.as_u16(), body)
    }

    async fn post_vi(app: &TestApp, cookie: &str, body: &str) -> Reply {
        post_form_from(
            app,
            HOST,
            "/admin/settings/reset",
            cookie,
            body,
            &[("accept-language", b"vi")],
            None,
        )
        .await
    }

    async fn description(app: &TestApp) -> Option<String> {
        featherpost::repo::settings::get(&app.db.read, "site_description")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn system_page_shows_reset_card_for_admin_only() {
        let app = app_with(&[]).await;
        let admin = signed_in(&app).await;
        let (status, body) = vi_page(&app, &admin, "/admin/settings/system").await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains(r#"href="/admin/settings/reset""#), "{body}");
        assert!(body.contains("Khôi phục mặc định…"), "{body}");
        // Other sections do not show it.
        let (_, body) = vi_page(&app, &admin, "/admin/settings/account").await;
        assert!(!body.contains(r#"href="/admin/settings/reset""#));

        let editor = signed_in_as(&app, "editor").await;
        for path in ["/admin/settings", "/admin/settings/system"] {
            let (_, body) = vi_page(&app, &editor, path).await;
            assert!(!body.contains(r#"href="/admin/settings/reset""#), "{path}");
        }
    }

    #[tokio::test]
    async fn non_admin_gets_not_found() {
        let app = app_with(&[]).await;
        featherpost::repo::settings::set(&app.db.write, "site_description", "Test")
            .await
            .unwrap();
        for role in ["editor", "author"] {
            let cookie = signed_in_as(&app, role).await;
            let (status, _) = vi_page(&app, &cookie, "/admin/settings/reset").await;
            assert_eq!(status, 404, "{role}");
            let reply = post_vi(&app, &cookie, &format!("_csrf={CSRF}&title=FEATHERPOST")).await;
            assert_eq!(reply.0, 404, "{role}");
        }
        assert_eq!(description(&app).await.as_deref(), Some("Test"));
    }

    #[tokio::test]
    async fn reset_confirm_lists_and_gates() {
        let app = app_with(&[]).await;
        let admin = signed_in(&app).await;
        let (status, body) = vi_page(&app, &admin, "/admin/settings/reset").await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("Sẽ xóa"), "{body}");
        assert!(body.contains("Được giữ"), "{body}");
        assert!(
            body.contains("Gõ “<strong>FEATHERPOST</strong>” để xác nhận"),
            "{body}"
        );
        assert!(body.contains(r#"data-reset-title="FEATHERPOST""#), "{body}");
        assert!(body.contains(r#"aria-label="Đường dẫn""#), "{body}");
        // No backup place: the warning and the export link.
        assert!(body.contains("Chưa có bản sao lưu dùng được."), "{body}");
        assert!(body.contains(r#"href="/admin/export""#), "{body}");
        assert!(!body.contains(r#"action="/admin/backup/run""#), "{body}");
        // Not blocked: the button works without JavaScript too.
        assert!(body.contains(r#"data-blocked="false""#), "{body}");
        let submit = body
            .split("data-reset-submit")
            .nth(1)
            .and_then(|rest| rest.split('>').next())
            .unwrap();
        assert!(!submit.contains("disabled"), "{submit}");
    }

    #[tokio::test]
    async fn reset_confirm_needs_backup_disables_submit() {
        let app = app_with(&S3).await;
        let admin = signed_in(&app).await;
        let (status, body) = vi_page(&app, &admin, "/admin/settings/reset").await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("Hãy sao lưu trước khi khôi phục."), "{body}");
        assert!(body.contains(r#"action="/admin/backup/run""#), "{body}");
        assert!(
            body.contains(r#"name="return_to" value="/admin/settings/reset""#),
            "{body}"
        );
        assert!(body.contains("Sao lưu ngay"), "{body}");
        assert!(body.contains(r#"data-blocked="true""#), "{body}");
        let submit = body
            .split("data-reset-submit")
            .nth(1)
            .and_then(|rest| rest.split('>').next())
            .unwrap();
        assert!(submit.contains("disabled"), "{submit}");

        // "Back up now" comes back to the confirm page.
        let reply = post_vi(&app, &admin, &format!("_csrf={CSRF}&title=FEATHERPOST")).await;
        assert_eq!(reply.0, 422, "{}", reply.2);
        assert!(reply.2.contains("Cần sao lưu trước khi khôi phục."));
        let back = post_form_from(
            &app,
            HOST,
            "/admin/backup/run",
            &admin,
            &format!("_csrf={CSRF}&return_to=%2Fadmin%2Fsettings%2Freset"),
            &[],
            None,
        )
        .await;
        assert_eq!(back.0, 303, "{}", back.2);
        assert_eq!(back.1["location"], "/admin/settings/reset?notice=started");
        let (_, body) = vi_page(&app, &admin, "/admin/settings/reset?notice=started").await;
        // The run was asked for: the page follows it.
        assert!(body.contains("data-backup-running"), "{body}");
    }

    #[tokio::test]
    async fn reset_post_wrong_title_is_422() {
        let app = app_with(&[]).await;
        featherpost::repo::settings::set(&app.db.write, "site_description", "Test")
            .await
            .unwrap();
        let admin = signed_in(&app).await;
        let reply = post_vi(&app, &admin, &format!("_csrf={CSRF}&title=featherpost")).await;
        assert_eq!(reply.0, 422, "{}", reply.2);
        assert!(reply.2.contains("Chữ xác nhận chưa đúng."), "{}", reply.2);
        // What was typed comes back.
        assert!(reply.2.contains(r#"value="featherpost""#), "{}", reply.2);
        assert!(reply.2.contains(r#"aria-invalid="true""#), "{}", reply.2);
        // A space after the word is a mismatch too.
        let reply = post_vi(&app, &admin, &format!("_csrf={CSRF}&title=FEATHERPOST+")).await;
        assert_eq!(reply.0, 422, "{}", reply.2);
        assert_eq!(description(&app).await.as_deref(), Some("Test"));
    }

    #[tokio::test]
    async fn reset_post_redirects_and_shows_notice() {
        let app = app_with(&[]).await;
        featherpost::repo::settings::set(&app.db.write, "site_description", "Test")
            .await
            .unwrap();
        let admin = signed_in(&app).await;
        let reply = post_vi(&app, &admin, &format!("_csrf={CSRF}&title=FEATHERPOST")).await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        assert_eq!(reply.1["location"], "/admin/settings/system?saved=reset");
        assert_eq!(description(&app).await, None);

        let (_, body) = vi_page(&app, &admin, "/admin/settings/system?saved=reset").await;
        assert!(body.contains("Đã khôi phục mặc định."), "{body}");
        let (status, body) = vi_page(&app, &admin, "/admin/audit").await;
        assert_eq!(status, 200, "{body}");
        assert!(
            body.contains("Khôi phục mặc định (0 theme, 0 thông báo,"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn reset_post_without_csrf_is_refused() {
        let app = app_with(&[]).await;
        featherpost::repo::settings::set(&app.db.write, "site_description", "Test")
            .await
            .unwrap();
        let admin = signed_in(&app).await;
        for body in ["title=FEATHERPOST", "_csrf=wrong-token&title=FEATHERPOST"] {
            let reply = post_vi(&app, &admin, body).await;
            assert_eq!(reply.0, 403, "{body}");
        }
        assert_eq!(description(&app).await.as_deref(), Some("Test"));
    }
}
