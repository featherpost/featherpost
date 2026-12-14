//! `/admin/export`: the page that downloads a full copy of the blog, and its
//! entry button on the Storage page.
mod common;

use std::collections::HashMap;
use std::io::Cursor;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Method, Request, header};
use common::*;
use http_body_util::BodyExt;
use tower::ServiceExt;

const HOST: &str = "localhost";
const S3: &[(&str, &str)] = &[
    ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
    ("BACKUP_S3_BUCKET", "b"),
    ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
    ("BACKUP_S3_SECRET_KEY", "s3-secret-key"),
];
const PASSPHRASE: (&str, &str) = ("BACKUP_PASSPHRASE", "a long enough passphrase");

/// `path` in Vietnamese, as the signed-in admin; `/` as the browser shows it.
async fn page(app: &TestApp, path: &str) -> String {
    let cookie = signed_in(app).await;
    let reply = get_with(
        app,
        HOST,
        path,
        &[("accept-language", b"vi"), ("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    reply.2.replace("&#x2f;", "/")
}

/// The opening tag of the element whose attributes contain `marker`.
fn tag_with<'a>(html: &'a str, marker: &str) -> &'a str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("{marker} not in:\n{html}"));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap();
    &html[start..=end]
}

fn put_files(app: &TestApp) {
    for (path, body) in [
        ("media/ab/1.jpg", &b"jpeg"[..]),
        ("pages/1/v1/index.html", b"<p>page</p>"),
    ] {
        let path = data_dir(app).join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
    }
}

async fn count(app: &TestApp, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

async fn admin_id(app: &TestApp) -> i64 {
    featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
        .id
}

/// POST the export form; the raw reply (the body may be a zip).
async fn post_export(
    app: &TestApp,
    cookie: &str,
    body: &str,
) -> (u16, HashMap<String, String>, Vec<u8>) {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/admin/export")
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, format!("https://{HOST}"))
        .header(header::ACCEPT_LANGUAGE, "vi")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap().to_string()))
        .collect();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

fn form(password: &str) -> String {
    format!(
        "_csrf={CSRF}&current_password={}",
        password.replace(' ', "+")
    )
}

#[tokio::test]
async fn page_shows_estimate_and_encryption() {
    let app = app_with(&[]).await;
    put_files(&app);
    let html = page(&app, "/admin/export").await;
    assert!(html.contains("<h1>Tải bản export toàn bộ</h1>"), "{html}");
    assert!(html.contains("Dung lượng ước tính"), "{html}");
    assert!(html.contains("Khoảng "), "{html}");
    assert!(html.contains(">Gồm<"), "{html}");
    assert!(html.contains("Database · 2 tệp"), "{html}");
    assert!(html.contains("Tên file: <code>featherpost-"), "{html}");
    assert!(html.contains(".zip</code>"), "{html}");
    // The sidebar has Storage active; the back links go there.
    assert!(
        tag_with(&html, "aria-current=\"page\" class=\"nav-item\"").contains("/admin/storage"),
        "{html}"
    );
    assert!(html.contains("aria-label=\"Quay lại Lưu trữ\""), "{html}");
    // No passphrase: the amber note.
    let note = tag_with(&html, "data-export-encryption");
    assert!(!note.contains("tone-ok"), "{note}");
    assert!(
        html.contains("<strong>Chưa mã hóa.</strong> File chứa toàn bộ blog, kể cả mã băm mật khẩu và email nhận cảnh báo. Cất ở nơi an toàn. Muốn file được mã hóa thì đặt <code>BACKUP_PASSPHRASE</code> khi cài."),
        "{html}"
    );
    // The form.
    let form = tag_with(&html, "action=\"/admin/export\"");
    assert!(form.contains("method=\"post\""), "{form}");
    assert!(html.contains("name=\"_csrf\""), "{html}");
    let input = tag_with(&html, "name=\"current_password\"");
    assert!(
        input.contains("autocomplete=\"current-password\""),
        "{input}"
    );
    assert!(html.contains("Mật khẩu hiện tại"), "{html}");
    assert!(
        html.contains("Nhập lại mật khẩu để xác nhận: file này chứa mọi dữ liệu của blog."),
        "{html}"
    );
    assert!(html.contains("Tải về</button>"), "{html}");
    assert!(!tag_with(&html, "data-export-submit").contains(" disabled"));
    assert!(html.contains("href=\"/admin/storage\">Hủy</a>"), "{html}");
    assert!(
        html.contains("<code>fpost restore --file &lt;tên file&gt;</code>"),
        "{html}"
    );

    // A passphrase: the green note.
    let app = app_with(&[PASSPHRASE]).await;
    let html = page(&app, "/admin/export").await;
    assert!(tag_with(&html, "data-export-encryption").contains("tone-ok"));
    assert!(
        html.contains("<strong>Đã mã hóa</strong> bằng passphrase đặt khi cài (<code>BACKUP_PASSPHRASE</code>). Khôi phục cần đúng passphrase đó."),
        "{html}"
    );
    assert!(!html.contains("Chưa mã hóa."), "{html}");
    // Never the passphrase itself.
    assert!(!html.contains(PASSPHRASE.1), "{html}");
}

#[tokio::test]
async fn wrong_password_starts_nothing() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let typed = "not the password at all";
    let (status, headers, body) = post_export(&app, &cookie, &form(typed)).await;
    let html = String::from_utf8(body).unwrap();
    assert_eq!(status, 200, "{html}");
    assert!(
        headers["content-type"].starts_with("text/html"),
        "{headers:?}"
    );
    assert!(html.contains("Mật khẩu hiện tại không đúng."), "{html}");
    assert!(!html.contains(typed), "{html}");
    assert_eq!(count(&app, "SELECT COUNT(*) FROM backup_runs").await, 0);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'account.export_password_failed'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'backup.export'"
        )
        .await,
        0
    );
    // The limiter counts it like the account forms: the fifth miss locks.
    let keys = [format!("user:{}", admin_id(&app).await)];
    assert!(app.state.limiter.check(&keys, Instant::now()).is_ok());
    for _ in 0..4 {
        post_export(&app, &cookie, &form(typed)).await;
    }
    assert!(app.state.limiter.check(&keys, Instant::now()).is_err());
    // Locked: even the right password starts nothing.
    let (status, _, _) = post_export(&app, &cookie, &form(PASSWORD)).await;
    assert_eq!(status, 429);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM backup_runs").await, 0);
}

#[tokio::test]
async fn download_streams_zip() {
    let app = app_with(&[]).await;
    put_files(&app);
    let cookie = signed_in(&app).await;
    let (status, headers, body) = post_export(&app, &cookie, &form(PASSWORD)).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(headers["content-type"], "application/zip");
    let disposition = &headers["content-disposition"];
    let name = disposition
        .strip_prefix("attachment; filename=\"")
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("{disposition}"));
    let stamp = name
        .strip_prefix("featherpost-")
        .and_then(|rest| rest.strip_suffix(".zip"))
        .unwrap_or_else(|| panic!("{name}"));
    assert_eq!(stamp.len(), "20261212T000000Z".len(), "{stamp}");
    assert_eq!(headers["cache-control"], "no-store");
    assert!(!headers.contains_key("content-length"), "{headers:?}");

    let mut zip = zip::ZipArchive::new(Cursor::new(body)).unwrap();
    assert!(zip.len() >= 3, "{}", zip.len());
    let last = zip
        .by_index(zip.len() - 1)
        .unwrap()
        .name()
        .unwrap()
        .to_string();
    assert!(last.starts_with("manifests/"), "{last}");

    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'backup.export'"
        )
        .await,
        1
    );
    // The run row ends as the run ends.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let row: Option<(String, String, i64)> = sqlx::query_as(
            "SELECT status, destination, files_new FROM backup_runs WHERE kind = 'export'",
        )
        .fetch_optional(&app.db.read)
        .await
        .unwrap();
        match row {
            Some((status, destination, files)) if status != "running" => {
                assert_eq!(status, "success");
                assert_eq!(destination, "download");
                assert_eq!(files, 2);
                break;
            }
            _ => {
                assert!(Instant::now() < deadline, "the run never ended: {row:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    // History shows it.
    let html = page(&app, "/admin/storage/backups").await;
    assert!(html.contains("Tải về máy"), "{html}");
}

#[tokio::test]
async fn busy_page_disables_button() {
    let app = app_with(S3).await;
    featherpost::repo::backups::insert_run(&app.db.write, "manual", "s3", None)
        .await
        .unwrap()
        .unwrap();
    let html = page(&app, "/admin/export").await;
    assert!(html.contains("Đang sao lưu, thử lại sau ít phút"), "{html}");
    assert!(tag_with(&html, "data-export-submit").contains(" disabled"));

    let cookie = signed_in(&app).await;
    let (status, headers, _) = post_export(&app, &cookie, &form(PASSWORD)).await;
    assert_eq!(status, 303);
    assert_eq!(headers["location"], "/admin/export?notice=busy");
    assert_eq!(count(&app, "SELECT COUNT(*) FROM backup_runs").await, 1);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'backup.export'"
        )
        .await,
        0
    );
    let html = page(&app, "/admin/export?notice=busy").await;
    assert_eq!(html.matches("Đang sao lưu, thử lại sau ít phút").count(), 1);
}

#[tokio::test]
async fn requires_csrf_and_login() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, _) = post_export(&app, &cookie, "current_password=x").await;
    assert_eq!(status, 403);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM backup_runs").await, 0);

    let (status, headers, _) = get(&app, HOST, "/admin/export").await;
    assert_eq!(status, 303);
    assert!(
        headers["location"].starts_with("/admin/login"),
        "{headers:?}"
    );
}

#[tokio::test]
async fn links_open_export_page() {
    const LINK: &str = "href=\"/admin/export\"";
    // With a destination: next to "Back up now".
    let app = app_with(S3).await;
    let html = page(&app, "/admin/storage").await;
    let button = tag_with(&html, LINK);
    assert!(button.contains("class=\"button"), "{button}");
    assert!(html.contains("Tải bản export (.zip)</a>"), "{html}");
    let run = html.find("data-run-now").unwrap();
    let export = html.find(LINK).unwrap();
    let history = html.find("href=\"/admin/storage/backups\"").unwrap();
    assert!(run < export && export < history, "{html}");

    // Without one: next to "Backup settings".
    let app = app_with(&[]).await;
    let html = page(&app, "/admin/storage").await;
    assert!(html.contains("Tải bản export (.zip)</a>"), "{html}");
    let settings = html.find("href=\"/admin/settings/backup\"").unwrap();
    let export = html.find(LINK).unwrap();
    let guide = html.find(">Hướng dẫn</a>").unwrap();
    assert!(settings < export && export < guide, "{html}");

    // Settings › System has no export link.
    for path in ["/admin/settings/system", "/admin/settings"] {
        let html = page(&app, path).await;
        assert!(!html.contains("/admin/export"), "{path}: {html}");
    }
}
