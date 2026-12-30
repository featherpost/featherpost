//! Admin › Portfolio: the empty screen, the page's status and content, its
//! links with the blog, the CV as PDF, and deleting it.

mod common;

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::*;
use featherpost::repo;
use featherpost::services::portfolio::{self, PDF_MAX};
use featherpost::services::storage::DiskUsage;
use featherpost::services::users::User;
use tower::ServiceExt;

const HOST: &str = "localhost";
const ADMIN: &str = "admin.example.com";
const SCREEN: &str = "/admin/portfolio";
const PDF: &[u8] = b"%PDF-1.4\nthe cv";
const MENU_ITEM: &str = r#"<a href="https://me.example.com/">"#;

async fn page(app: &TestApp, cookie: &str, path: &str) -> String {
    let (status, _, body) = get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

/// The portfolio on its own domain.
async fn own_page(app: &TestApp, path: &str) -> Reply {
    get(app, PORTFOLIO_HOST, path).await
}

/// POST one of the section's forms (only the CSRF field).
/// The portfolio's post, as the screen's forms name it; 0 without one.
async fn shown(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT id FROM posts WHERE placement = 'portfolio'")
        .fetch_optional(&app.db.read)
        .await
        .unwrap()
        .unwrap_or(0)
}

async fn submit(app: &TestApp, cookie: &str, action: &str) -> Reply {
    let path = format!("{SCREEN}/{action}");
    let page = match action {
        "publish" | "unpublish" => format!("&page={}", shown(app).await),
        _ => String::new(),
    };
    post_form_from(
        app,
        HOST,
        &path,
        cookie,
        &format!("_csrf={CSRF}{page}"),
        &[],
        None,
    )
    .await
}

async fn upload_pdf(app: &TestApp, cookie: &str, name: &str, bytes: &[u8]) -> Reply {
    let path = format!("{SCREEN}/pdf");
    post_multipart(app, HOST, &path, cookie, Some(CSRF), name, bytes).await
}

fn location(reply: &Reply) -> &str {
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    &reply.1["location"]
}

async fn admin(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn stored(app: &TestApp) -> Option<portfolio::Pdf> {
    let admin = admin(app).await;
    portfolio::overview(&app.state.portfolio_parts(), &admin)
        .await
        .unwrap()
        .pdf
}

/// Say the content changed after the PDF was last checked.
async fn make_stale(app: &TestApp) {
    sqlx::query(
        "UPDATE portfolio_page SET content_changed_at = '2026-12-12T08:00:00.000Z', \
         pdf_checked_at = '2026-12-01T08:00:00.000Z' WHERE id = 1",
    )
    .execute(&app.db.write)
    .await
    .unwrap();
}

/// The part of `html` from the element with this `id` to the next `</section>`.
fn section<'a>(html: &'a str, id: &str) -> &'a str {
    let at = html
        .find(&format!(r#"id="{id}""#))
        .unwrap_or_else(|| panic!("no #{id}: {html}"));
    let end = html[at..].find("</section>").unwrap();
    &html[at..at + end]
}

/// No file of an upload is left in `tmp/upload/`.
fn assert_no_leftovers(app: &TestApp) {
    let dir = data_dir(app).join("tmp/upload");
    let left = std::fs::read_dir(&dir).map(Iterator::count).unwrap_or(0);
    assert_eq!(left, 0, "{}", dir.display());
}

/// The hidden fields of the section's form posting to `action`, as a form
/// body after the CSRF field.
fn hidden_fields(body: &str, action: &str) -> String {
    let start = body
        .find(&format!(r#"action="{SCREEN}/{action}""#))
        .unwrap_or_else(|| panic!("no form for {action}: {body}"));
    let form = &body[start..start + body[start..].find("</form>").unwrap()];
    let mut fields = vec![format!("_csrf={CSRF}")];
    for input in form.split("<input ").skip(1) {
        let attr = |name: &str| {
            let (_, rest) = input.split_once(&format!(r#"{name}=""#))?;
            Some(rest.split_once('"')?.0.to_string())
        };
        if let (Some(name), Some(value)) = (attr("name"), attr("value"))
            && name != "_csrf"
        {
            fields.push(format!("{name}={value}"));
        }
    }
    fields.join("&")
}

async fn send_form(app: &TestApp, cookie: &str, action: &str, body: &str) -> Reply {
    let path = format!("{SCREEN}/{action}");
    post_form_from(app, HOST, &path, cookie, body, &[], None).await
}

async fn send_label(app: &TestApp, cookie: &str, label: &str) -> Reply {
    let body = format!("_csrf={CSRF}&label={}", urlencode(label));
    send_form(app, cookie, "pdf/label", &body).await
}

/// Percent-encode a form value.
fn urlencode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A request body that notes when anybody reads it.
struct Watched(Arc<AtomicBool>);

impl http_body::Body for Watched {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        self.0.store(true, Ordering::SeqCst);
        Poll::Ready(None)
    }
}

#[tokio::test]
async fn editor_gets_404_before_the_body() {
    let app = portfolio_app().await;
    portfolio_post(&app, false).await;
    let routes: Vec<_> = routes::registered_routes()
        .into_iter()
        .filter(|(_, path)| path.starts_with(&format!("{SCREEN}/")))
        .collect();
    assert!(routes.len() >= 9, "{routes:?}");
    let admin = signed_in(&app).await;
    let send = async |cookie: &str, method: &str, path: &str| {
        let read = Arc::new(AtomicBool::new(false));
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, "https://localhost")
            .header(header::COOKIE, cookie)
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=X")
            .body(Body::new(Watched(read.clone())))
            .unwrap();
        let status = app.router.clone().oneshot(req).await.unwrap().status();
        (status, read.load(Ordering::SeqCst))
    };
    // The watch works: an administrator's upload is read.
    let got = send(&admin, "POST", &format!("{SCREEN}/pdf")).await;
    assert_eq!(got, (StatusCode::FORBIDDEN, true));
    for role in ["editor", "author"] {
        let cookie = signed_in_as(&app, role).await;
        assert_eq!(
            send(&cookie, "GET", SCREEN).await,
            (StatusCode::NOT_FOUND, false)
        );
        for (method, path) in &routes {
            let got = send(&cookie, method, path).await;
            assert_eq!(
                got,
                (StatusCode::NOT_FOUND, false),
                "{role} {method} {path}"
            );
        }
    }
}

#[tokio::test]
async fn pdf_upload_replace_remove_confirm() {
    let app = portfolio_app().await;
    portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    let card = async || {
        let body = page(&app, &cookie, SCREEN).await;
        section(&body, "cv-pdf").to_string()
    };
    let html = card().await;
    assert!(html.contains("Choose PDF") && !html.contains("/pdf/remove"));
    assert!(
        html.contains("Without a PDF, the page has no download button."),
        "{html}"
    );

    let reply = upload_pdf(&app, &cookie, "minh-an.pdf", PDF).await;
    assert_eq!(location(&reply), "/admin/portfolio?saved=pdf#cv-pdf");
    assert_no_leftovers(&app);
    let html = card().await;
    assert!(html.contains("minh-an.pdf") && html.contains("15 B"));
    assert!(html.contains("Replace PDF") && html.contains("/pdf/remove"));
    assert!(!html.contains("/pdf/confirm"));
    assert_eq!(own_page(&app, "/cv.pdf").await.0, StatusCode::OK);

    // Replaced under another name: the new file is the one served.
    upload_pdf(&app, &cookie, "new.pdf", b"%PDF-1.7 new").await;
    assert_eq!(stored(&app).await.unwrap().name, "new.pdf");
    assert_eq!(own_page(&app, "/cv.pdf").await.2, "%PDF-1.7 new");

    make_stale(&app).await;
    let html = card().await;
    assert!(html.contains("The page changed on <time "), "{html}");
    assert!(html.contains("2026-12-12"));
    assert!(html.contains("The PDF is still right"));
    let confirm = hidden_fields(&html, "pdf/confirm");
    let reply = send_form(&app, &cookie, "pdf/confirm", &confirm).await;
    let to = "/admin/portfolio?saved=pdf_confirmed#cv-pdf";
    assert_eq!(location(&reply), to);
    assert!(!card().await.contains("/pdf/confirm"));

    // Gone from the disk: said here, and readers get no button.
    let sha256 = stored(&app).await.unwrap().sha256;
    let path = portfolio::pdf_path(&data_dir(&app).join("pages"), &sha256);
    std::fs::remove_file(path).unwrap();
    let html = card().await;
    assert!(html.contains("The file is missing on the server"), "{html}");
    assert!(html.contains("new.pdf"), "{html}");

    let remove = hidden_fields(&html, "pdf/remove");
    let reply = send_form(&app, &cookie, "pdf/remove", &remove).await;
    let to = "/admin/portfolio?saved=pdf_removed#cv-pdf";
    assert_eq!(location(&reply), to);
    assert!(stored(&app).await.is_none());
    assert!(card().await.contains("Choose PDF"));
    // Nothing left to confirm (another tab): the card says so.
    let reply = send_form(&app, &cookie, "pdf/confirm", &confirm).await;
    assert_eq!(
        location(&reply),
        "/admin/portfolio?saved=pdf_changed#cv-pdf"
    );
}

#[tokio::test]
async fn refused_pdf_shows_in_its_card() {
    let app = portfolio_app().await;
    portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    upload_pdf(&app, &cookie, "cv.pdf", PDF).await;
    let before = stored(&app).await.unwrap();

    let mut large = PDF.to_vec();
    large.resize(PDF_MAX as usize + 1, b'x');
    let mut over_the_body_limit = PDF.to_vec();
    over_the_body_limit.resize(PDF_MAX as usize + 2 * 1024 * 1024, b'x');
    let too_large = "The PDF is larger than 10 MB.";
    for (bytes, message) in [
        (b"hello".to_vec(), "The file is not a PDF."),
        (large, too_large),
        (over_the_body_limit, too_large),
        (Vec::new(), "No PDF arrived. Choose the file again."),
    ] {
        let reply = upload_pdf(&app, &cookie, "other.pdf", &bytes).await;
        assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{message}");
        let card = section(&reply.2, "cv-pdf");
        let alert = format!(r#"<p class="alert" role="alert">{message}"#);
        assert!(card.contains(&alert), "{card}");
        assert!(card.contains("cv.pdf"));
        assert!(!section(&reply.2, "portfolio").contains(r#"role="alert""#));
        assert_eq!(stored(&app).await.unwrap(), before);
        assert_no_leftovers(&app);
    }

    *app.state.disk_probe.write().unwrap() = Some(DiskUsage::new(100_000_000_000, 4_000_000_000));
    let reply = upload_pdf(&app, &cookie, "other.pdf", PDF).await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY);
    let card = section(&reply.2, "cv-pdf");
    assert!(card.contains("The disk is almost full (96%)."), "{card}");
    assert!(card.contains(r#"<a href="/admin/storage">"#));
    assert_eq!(stored(&app).await.unwrap(), before);

    // Reloading the address of a refusal leads back to the section.
    for action in ["pdf", "publish"] {
        let path = format!("{SCREEN}/{action}");
        let reply = get_with(&app, HOST, &path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(location(&reply), SCREEN);
    }
}

#[tokio::test]
async fn pdf_needs_the_token() {
    let app = portfolio_app().await;
    portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    let path = format!("{SCREEN}/pdf");
    for token in [None, Some("wrong")] {
        let reply = post_multipart(&app, HOST, &path, &cookie, token, "cv.pdf", PDF).await;
        assert_eq!(reply.0, StatusCode::FORBIDDEN);
    }
    assert!(stored(&app).await.is_none());
}

/// "Remove" and "The PDF is still right" act only on what their tab
/// showed: after a change in another tab, or from a form without the
/// fields, nothing changes and the card says why.
#[tokio::test]
async fn pdf_forms_from_an_old_tab_change_nothing() {
    let app = portfolio_app().await;
    portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    let changed = "/admin/portfolio?saved=pdf_changed#cv-pdf";
    upload_pdf(&app, &cookie, "a.pdf", PDF).await;
    make_stale(&app).await;
    let old_tab = page(&app, &cookie, SCREEN).await;
    let old_remove = hidden_fields(&old_tab, "pdf/remove");
    let old_confirm = hidden_fields(&old_tab, "pdf/confirm");
    assert!(old_remove.contains("&pdf="), "{old_remove}");
    assert!(
        old_confirm.contains("&changed_at=2026-12-12T08:00:00.000Z"),
        "{old_confirm}"
    );

    // Another tab replaces the PDF.
    upload_pdf(&app, &cookie, "b.pdf", b"%PDF-1.7 b").await;
    make_stale(&app).await;
    for (action, body) in [("pdf/remove", &old_remove), ("pdf/confirm", &old_confirm)] {
        assert_eq!(
            location(&send_form(&app, &cookie, action, body).await),
            changed
        );
    }
    // Another tab changes the page.
    let tab = page(&app, &cookie, SCREEN).await;
    let confirm = hidden_fields(&tab, "pdf/confirm");
    sqlx::query("UPDATE portfolio_page SET content_changed_at = '2026-12-13T08:00:00.000Z'")
        .execute(&app.db.write)
        .await
        .unwrap();
    let reply = send_form(&app, &cookie, "pdf/confirm", &confirm).await;
    assert_eq!(location(&reply), changed);
    // A form from before the fields existed.
    for action in ["pdf/remove", "pdf/confirm"] {
        assert_eq!(location(&submit(&app, &cookie, action).await), changed);
    }
    let pdf = stored(&app).await.unwrap();
    assert_eq!((pdf.name.as_str(), pdf.stale), ("b.pdf", true));

    for (lang, notice) in [
        ("en", "The PDF or the page changed in another tab"),
        ("vi", "PDF hoặc trang đã thay đổi ở một tab khác"),
    ] {
        let headers: &[(&str, &[u8])] = &[
            ("cookie", cookie.as_bytes()),
            ("accept-language", lang.as_bytes()),
        ];
        let (_, _, body) = get_with(&app, HOST, changed, headers).await;
        assert!(section(&body, "cv-pdf").contains(notice), "{lang}: {body}");
    }

    // The forms of the page as it is now work.
    let tab = page(&app, &cookie, SCREEN).await;
    let reply = send_form(
        &app,
        &cookie,
        "pdf/confirm",
        &hidden_fields(&tab, "pdf/confirm"),
    )
    .await;
    assert_eq!(
        location(&reply),
        "/admin/portfolio?saved=pdf_confirmed#cv-pdf"
    );
    let tab = page(&app, &cookie, SCREEN).await;
    let reply = send_form(
        &app,
        &cookie,
        "pdf/remove",
        &hidden_fields(&tab, "pdf/remove"),
    )
    .await;
    assert_eq!(
        location(&reply),
        "/admin/portfolio?saved=pdf_removed#cv-pdf"
    );
    assert!(stored(&app).await.is_none());
}

/// "Button text" in the PDF card: saved, shown on the button and in the
/// admin's sample, refused past 40 characters with the text kept, reset
/// when empty, audited, and gone with the page.
#[tokio::test]
async fn the_download_button_text() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, SCREEN).await;
    assert!(!body.contains("/pdf/label"), "no field without a PDF");
    upload_pdf(&app, &cookie, "a.pdf", PDF).await;
    let card = section(&page(&app, &cookie, SCREEN).await, "cv-pdf").to_string();
    assert!(
        card.contains(r#"action="/admin/portfolio/pdf/label#cv-pdf""#),
        "{card}"
    );
    assert!(
        card.contains(r#"maxlength="40" value="" placeholder="Download CV (PDF)""#),
        "{card}"
    );

    let reply = send_label(&app, &cookie, "  Download   portfolio ").await;
    assert_eq!(location(&reply), "/admin/portfolio?saved=pdf_label#cv-pdf");
    let body = page(&app, &cookie, "/admin/portfolio?saved=pdf_label").await;
    let card = section(&body, "cv-pdf");
    assert!(card.contains("Button text saved."), "{card}");
    assert!(card.contains(r#"value="Download portfolio""#), "{card}");
    // In the drawing of the bar, and on the page.
    assert!(section(&body, "links").contains(r#"<span class="bar-get">Download portfolio</span>"#));
    assert!(
        own_page(&app, "/")
            .await
            .2
            .contains("<span>Download portfolio</span>")
    );
    let (action, detail): (String, String) =
        sqlx::query_as("SELECT action, detail FROM audit_log ORDER BY id DESC LIMIT 1")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(action, "portfolio.pdf_label");
    assert!(detail.contains("Download portfolio"), "{detail}");

    // Too long: refused in the card, the typed text kept, nothing saved.
    let long = "x".repeat(41);
    let reply = send_label(&app, &cookie, &long).await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY);
    let card = section(&reply.2, "cv-pdf");
    assert!(
        card.contains("The button text is longer than 40 characters."),
        "{card}"
    );
    assert!(card.contains(&format!(r#"value="{long}""#)), "{card}");
    assert_eq!(
        stored(&app).await.unwrap().label.as_deref(),
        Some("Download portfolio")
    );

    // Kept when the PDF is replaced; empty means the default.
    upload_pdf(&app, &cookie, "b.pdf", b"%PDF-1.7 b").await;
    assert_eq!(
        stored(&app).await.unwrap().label.as_deref(),
        Some("Download portfolio")
    );
    send_label(&app, &cookie, "   ").await;
    assert_eq!(stored(&app).await.unwrap().label, None);
    assert!(
        own_page(&app, "/")
            .await
            .2
            .contains("<span>Download CV (PDF)</span>")
    );

    // Deleting the page forgets it.
    send_label(&app, &cookie, "Download CV").await;
    let sha256 = stored(&app).await.unwrap().sha256;
    let form = format!("_csrf={CSRF}&page={id}&pdf={sha256}");
    send_form(&app, &cookie, "delete", &form).await;
    let label: Option<String> = sqlx::query_scalar("SELECT pdf_label FROM portfolio_page")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(label, None);
    // A form for it with no page: a 303 to the section.
    let reply = get_with(
        &app,
        HOST,
        &format!("{SCREEN}/pdf/label"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(location(&reply), SCREEN);
}

#[tokio::test]
async fn actions_need_a_page() {
    let app = portfolio_app().await;
    let cookie = signed_in(&app).await;
    for action in ["publish", "unpublish", "preview"] {
        let reply = submit(&app, &cookie, action).await;
        assert_eq!(reply.0, StatusCode::NOT_FOUND, "{action}");
    }
}

/// A delete form from a tab that showed another page, or no page field,
/// changes nothing. With no page at all there is nothing to do.
#[tokio::test]
async fn delete_from_an_old_tab_changes_nothing() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    let changed = "/admin/portfolio?saved=changed";
    let other = format!("_csrf={CSRF}&page={}", id + 1);
    assert_eq!(
        location(&send_form(&app, &cookie, "delete", &other).await),
        changed
    );
    assert_eq!(location(&submit(&app, &cookie, "delete").await), changed);
    assert_eq!(placement(&app, id).await.0, "portfolio");
    for (lang, notice) in [
        ("en", "The portfolio changed in another tab"),
        ("vi", "Trang Portfolio đã thay đổi ở một tab khác"),
    ] {
        let headers: &[(&str, &[u8])] = &[
            ("cookie", cookie.as_bytes()),
            ("accept-language", lang.as_bytes()),
        ];
        let (_, _, body) = get_with(&app, HOST, changed, headers).await;
        assert!(body.contains(notice), "{lang}: {body}");
    }

    let form = format!("_csrf={CSRF}&page={id}");
    let deleted = "/admin/portfolio?saved=deleted";
    assert_eq!(
        location(&send_form(&app, &cookie, "delete", &form).await),
        deleted
    );
    // Twice (another tab): already gone.
    assert_eq!(
        location(&send_form(&app, &cookie, "delete", &form).await),
        deleted
    );
    // Without the token: refused.
    let reply = send_form(&app, &cookie, "delete", &format!("page={id}")).await;
    assert_eq!(reply.0, StatusCode::FORBIDDEN);
    // Reloading the form's address leads back to the section.
    let reply = get_with(
        &app,
        HOST,
        &format!("{SCREEN}/delete"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(location(&reply), SCREEN);
}

/// The placement, status and trash time of post `id`.
async fn placement(app: &TestApp, id: i64) -> (String, String, Option<String>) {
    sqlx::query_as("SELECT placement, status, deleted_at FROM posts WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

#[tokio::test]
async fn empty_screen() {
    let app = portfolio_app().await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, SCREEN).await;
    // Its own item of the menu, after Blog; on phones under More.
    let item = r#"<a href="/admin/portfolio" aria-current="page" class="nav-item""#;
    let blog = body.find(r#"href="/admin/blog""#).unwrap();
    assert!(blog < body.find(item).unwrap(), "{body}");
    assert!(body.contains(r#"<a href="/admin/more" aria-current="page" class="tab""#));
    assert!(
        page(&app, &cookie, "/admin/more")
            .await
            .contains(r#"href="/admin/portfolio""#)
    );

    let card = section(&body, "portfolio");
    assert!(
        card.contains(r#"action="/admin/import?target=portfolio""#),
        "{card}"
    );
    assert!(card.contains(r#"<input type="hidden" name="target" value="portfolio">"#));
    assert!(card.contains(r#"accept=".html,.htm,.zip""#), "{card}");
    assert!(
        !card.contains(".md") && !card.contains("about-write"),
        "{card}"
    );
    assert!(body.contains("Links to other sites:"), "{body}");
    assert!(body.contains("import.js"));
    let pdf = section(&body, "cv-pdf");
    assert!(
        pdf.contains(r#"aria-disabled="true""#) && pdf.contains("Optional"),
        "{pdf}"
    );
    assert!(!pdf.contains("<form"), "{pdf}");
    // Nothing to link or delete yet.
    assert!(!body.contains(r#"id="links""#) && !body.contains("Delete page"));

    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let body = page(&app, &cookie, SCREEN).await;
    for text in [
        "Nội dung trang",
        "Không phải file CV tải về:",
        "CV dạng PDF",
        "(bước 1)",
    ] {
        assert!(body.contains(text), "{text}");
    }
}

/// A PDF that came from the About page shows before there is a page, and
/// can be removed.
#[tokio::test]
async fn a_moved_pdf_shows_without_a_page() {
    let app = portfolio_app().await;
    let cookie = signed_in(&app).await;
    upload_pdf(&app, &cookie, "old-cv.pdf", PDF).await;
    sqlx::query("UPDATE portfolio_page SET pdf_from_about = 1")
        .execute(&app.db.write)
        .await
        .unwrap();
    let body = page(&app, &cookie, SCREEN).await;
    let card = section(&body, "cv-pdf");
    assert!(card.contains("old-cv.pdf"), "{card}");
    assert!(card.contains("Moved from the About page."), "{card}");
    let remove = hidden_fields(&body, "pdf/remove");
    location(&send_form(&app, &cookie, "pdf/remove", &remove).await);
    assert!(stored(&app).await.is_none());
}

#[tokio::test]
async fn draft_then_published() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, SCREEN).await;
    let card = section(&body, "portfolio");
    assert!(
        card.contains(">Draft<") && card.contains("Publish it so others can open me.example.com."),
        "{card}"
    );
    assert!(card.contains(&format!(r#"href="/admin/posts/{id}/html""#)));
    assert!(card.contains(&format!(
        r##"href="/admin/posts/{id}/html#html-versions-heading""##
    )));
    assert!(card.contains("HTML · version 1 · <time "), "{card}");
    let preview = submit(&app, &cookie, "preview").await;
    assert!(location(&preview).starts_with("/preview/"));

    assert!(!page(&app, "", "/").await.contains(MENU_ITEM));
    let reply = submit(&app, &cookie, "publish").await;
    assert_eq!(location(&reply), "/admin/portfolio?saved=published");
    assert!(page(&app, "", "/").await.contains(MENU_ITEM));
    assert_eq!(own_page(&app, "/").await.0, StatusCode::OK);
    // Twice (another tab): the screen shows the page as it is.
    assert_eq!(location(&submit(&app, &cookie, "publish").await), SCREEN);
    let body = page(&app, &cookie, SCREEN).await;
    let card = section(&body, "portfolio");
    assert!(card.contains("me.example.com · "), "{card}");
    assert!(card.contains("shown in the blog&#x27;s menu"), "{card}");

    let reply = submit(&app, &cookie, "unpublish").await;
    assert_eq!(location(&reply), "/admin/portfolio?saved=unpublished");
    assert_eq!(own_page(&app, "/").await.0, StatusCode::NOT_FOUND);
    let log = page(&app, &cookie, "/admin/audit?kind=portfolio").await;
    assert!(log.contains("Published the portfolio"), "{log}");
    assert!(log.contains("Unpublished the portfolio"), "{log}");
}

/// Each switch alone; then a form from a tab that showed another page.
#[tokio::test]
async fn the_two_links() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    let save = async |page: i64, fields: &str| {
        let body = format!("_csrf={CSRF}&page={page}{fields}");
        location(&send_form(&app, &cookie, "links", &body).await).to_string()
    };
    let states = async || {
        let blog = page(&app, "", "/").await.contains(MENU_ITEM);
        let home = own_page(&app, "/").await.2.contains("fp-home\"");
        (home, blog)
    };
    assert_eq!(states().await, (true, true));
    let saved = "/admin/portfolio?saved=links#links";
    assert_eq!(save(id, "&to_blog=on").await, saved);
    assert_eq!(states().await, (true, false));
    let body = page(&app, &cookie, "/admin/portfolio?saved=links").await;
    let card = section(&body, "links");
    assert!(card.contains("Links saved."), "{card}");
    assert!(
        card.contains(r#"name="to_blog" value="on" checked>"#),
        "{card}"
    );
    assert!(card.contains(r#"name="in_menu" value="on">"#), "{card}");
    assert!(section(&body, "portfolio").contains("not in the blog&#x27;s menu"));
    assert_eq!(save(id, "&in_menu=on").await, saved);
    assert_eq!(states().await, (false, true));

    let changed = "/admin/portfolio?saved=changed";
    assert_eq!(save(id + 1, "&to_blog=on").await, changed);
    assert_eq!(save(0, "").await, changed);
    assert_eq!(states().await, (false, true));
    // Deleted in another tab.
    let form = format!("_csrf={CSRF}&page={id}");
    location(&send_form(&app, &cookie, "delete", &form).await);
    assert_eq!(save(id, "&to_blog=on").await, changed);
    let log = page(&app, &cookie, "/admin/audit?kind=portfolio").await;
    assert_eq!(
        log.matches("Changed the links between the portfolio and the blog")
            .count(),
        2 * log.matches("Deleted the portfolio").count(),
        "{log}"
    );
}

/// The screen was drawn, then another tab changed the page: the button acts
/// on what it showed or not at all.
#[tokio::test]
async fn buttons_of_an_old_tab_change_nothing() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    let changed = "/admin/portfolio?saved=changed";
    let other = format!("_csrf={CSRF}&page={}", id + 1);
    for action in ["publish", "unpublish"] {
        let reply = send_form(&app, &cookie, action, &other).await;
        assert_eq!(location(&reply), changed, "{action}");
    }
    assert_eq!(placement(&app, id).await.1, "draft");
    let form = hidden_fields(&page(&app, &cookie, SCREEN).await, "publish");
    let reply = send_form(&app, &cookie, "publish", &form).await;
    assert_eq!(location(&reply), "/admin/portfolio?saved=published");

    // The question named one PDF; another one is not deleted with it.
    upload_pdf(&app, &cookie, "old.pdf", PDF).await;
    let ask = page(&app, &cookie, "/admin/portfolio?delete").await;
    let form = hidden_fields(&ask, "delete");
    let mut newer = PDF.to_vec();
    newer.extend_from_slice(b"\n%newer\n");
    upload_pdf(&app, &cookie, "new.pdf", &newer).await;
    assert_eq!(stored(&app).await.unwrap().name, "new.pdf");
    let reply = send_form(&app, &cookie, "delete", &form).await;
    assert_eq!(location(&reply), changed);
    assert_eq!(placement(&app, id).await.0, "portfolio");
    assert_eq!(stored(&app).await.unwrap().name, "new.pdf");
}

/// The question says only what the deletion changes.
#[tokio::test]
async fn the_delete_question_fits_the_page() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    let ask = page(&app, &cookie, "/admin/portfolio?delete").await;
    assert!(!ask.contains("stops opening"), "{ask}");
    assert!(!ask.contains("removes the CV"), "{ask}");
    submit(&app, &cookie, "publish").await;
    let links = format!("_csrf={CSRF}&page={id}&to_blog=on");
    send_form(&app, &cookie, "links", &links).await;
    let ask = page(&app, &cookie, "/admin/portfolio?delete").await;
    assert!(
        ask.contains("me.example.com stops opening at once."),
        "{ask}"
    );
}

/// "Delete page": asked first; the page goes to the trash as a draft and
/// its PDF for good. Restored, it is an ordinary post.
#[tokio::test]
async fn delete_the_page_and_its_pdf() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    upload_pdf(&app, &cookie, "minh-an.pdf", PDF).await;
    let sha256 = stored(&app).await.unwrap().sha256;
    let file = portfolio::pdf_path(&data_dir(&app).join("pages"), &sha256);
    assert!(file.exists());
    let body = page(&app, &cookie, SCREEN).await;
    assert!(body.contains(r##"href="/admin/portfolio?delete#portfolio-delete""##));
    assert!(!body.contains(r#"id="portfolio-delete""#));
    let ask = page(&app, &cookie, "/admin/portfolio?delete").await;
    assert!(ask.contains(r#"<body class="has-sheet">"#), "{ask}");
    let dialog = &ask[ask.find(r#"id="portfolio-delete""#).unwrap()..];
    assert!(dialog.contains("Delete the portfolio?"), "{dialog}");
    assert!(dialog.contains("me.example.com stops opening"), "{dialog}");
    assert!(dialog.contains("<strong>minh-an.pdf</strong>"), "{dialog}");

    let form = hidden_fields(&ask, "delete");
    let reply = send_form(&app, &cookie, "delete", &form).await;
    assert_eq!(location(&reply), "/admin/portfolio?saved=deleted");
    let (place, status, deleted_at) = placement(&app, id).await;
    assert_eq!(
        (place.as_str(), status.as_str()),
        ("portfolio_old", "draft")
    );
    assert!(deleted_at.is_some());
    assert!(stored(&app).await.is_none() && !file.exists());
    assert_eq!(own_page(&app, "/").await.0, StatusCode::NOT_FOUND);
    assert!(!page(&app, "", "/").await.contains(MENU_ITEM));
    let body = page(&app, &cookie, "/admin/portfolio?saved=deleted").await;
    assert!(body.contains(r#"<p class="notice notice-ok" role="status">Portfolio deleted."#));

    let admin = admin(&app).await;
    featherpost::services::posts::restore(&app.db, &admin, id)
        .await
        .unwrap();
    let (place, status, deleted_at) = placement(&app, id).await;
    assert_eq!(
        (place.as_str(), status.as_str(), deleted_at),
        ("post", "draft", None)
    );
}

/// The page's own page in the admin: its details and versions.
#[tokio::test]
async fn the_html_page_belongs_to_portfolio() {
    let app = portfolio_app().await;
    let id = portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/html")).await;
    assert!(
        body.contains(r#"class="back-link" href="/admin/portfolio""#),
        "{body}"
    );
    assert!(body.contains(r#"href="/admin/portfolio" aria-current="page""#));
    assert!(
        body.contains("Search engines and shared links mostly see"),
        "{body}"
    );
    assert!(
        body.contains(r#"href="https:&#x2f;&#x2f;me.example.com&#x2f;" target="_blank""#),
        "{body}"
    );
    for gone in [
        r#"name="slug""#,
        r#"name="tags""#,
        r#"value="schedule""#,
        r#"type="radio""#,
        "/trash",
    ] {
        assert!(!body.contains(gone), "{gone}");
    }
}

/// With an uploaded theme the menu item depends on the theme: said there.
#[tokio::test]
async fn the_menu_switch_names_the_theme_condition() {
    let app = portfolio_app().await;
    portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    let note = "only if the theme supports it";
    assert!(!page(&app, &cookie, SCREEN).await.contains(note));
    let admin = admin(&app).await;
    let parts = app.state.theme_parts();
    let zip = zip_of(&theme_files("paper", "1.0.0"));
    let permit = featherpost::services::staging::upload_permit().await;
    featherpost::services::themes::install(&parts, &admin, &zip, permit)
        .await
        .unwrap();
    featherpost::services::themes::activate(&parts, &admin, "paper@1.0.0")
        .await
        .unwrap();
    assert!(page(&app, &cookie, SCREEN).await.contains(note));
}

/// `html` with the slashes of its texts as a reader sees them.
fn plain(html: String) -> String {
    html.replace("&#x2f;", "/")
}

/// The address is under the page's name; the domain is not set here.
#[tokio::test]
async fn the_address_is_shown_with_the_page() {
    let single: &[(&str, &str)] = &[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", HOST)];
    for (app, address, link) in [
        (
            portfolio_app().await,
            "me.example.com",
            "https://me.example.com/",
        ),
        (app_with(single).await, "localhost/portfolio", "/portfolio"),
        (app_with(&[]).await, "/portfolio", "/portfolio"),
    ] {
        let id = portfolio_post(&app, false).await;
        let cookie = signed_in(&app).await;
        let body = plain(page(&app, &cookie, SCREEN).await);
        assert!(!body.contains(r#"id="domain""#), "{body}");
        let hint = format!("Publish it so others can open {address}.");
        assert!(section(&body, "portfolio").contains(&hint), "{body}");
        let body = format!("_csrf={CSRF}&page={id}");
        location(&send_form(&app, &cookie, "publish", &body).await);
        assert_eq!(placement(&app, id).await.1, "published");
        let body = plain(page(&app, &cookie, SCREEN).await);
        let card = section(&body, "portfolio");
        assert!(card.contains(&format!(">{address} · ")), "{card}");
        assert!(card.contains(&format!(r#"href="{link}""#)), "{card}");
        let html = plain(page(&app, &cookie, &format!("/admin/posts/{id}/html")).await);
        assert!(html.contains(&format!(r#"href="{link}""#)), "{html}");
        let ask = plain(page(&app, &cookie, "/admin/portfolio?delete").await);
        assert!(ask.contains(&format!("{address} stops opening")), "{ask}");
    }
}

/// Settings › System has the address, or says that there is none.
#[tokio::test]
async fn the_system_section_shows_the_address() {
    let single: &[(&str, &str)] = &[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", HOST)];
    for (app, host, shown) in [
        (split_app().await, ADMIN, "None"),
        (split_portfolio_app().await, ADMIN, "me.example.com"),
        (app_with(single).await, HOST, "localhost/portfolio"),
        (portfolio_app().await, HOST, "me.example.com"),
    ] {
        let cookie = signed_in(&app).await;
        let headers: &[(&str, &[u8])] = &[("cookie", cookie.as_bytes())];
        let (status, _, body) = get_with(&app, host, "/admin/settings/system", headers).await;
        assert_eq!(status, StatusCode::OK);
        let row = format!("<dt>Portfolio</dt><dd>{shown}</dd>");
        assert!(plain(body.clone()).contains(&row), "{row}: {body}");
    }
}

/// In split mode without a domain a draft can be made and previewed, not published: not
/// here, not on the page's own screen, not by a hand-made request.
#[tokio::test]
async fn split_without_a_domain_cannot_be_published() {
    let app = split_app().await;
    let host = ADMIN;
    let id = portfolio_post(&app, false).await;
    let cookie = signed_in(&app).await;
    let show = async |path: &str| {
        let headers: &[(&str, &[u8])] = &[("cookie", cookie.as_bytes())];
        get_with(&app, host, path, headers).await.2
    };
    let send = async |path: &str, fields: &str| {
        let body = format!("_csrf={CSRF}{fields}");
        post_form_from(&app, host, path, &cookie, &body, &[], None).await
    };
    let body = show(SCREEN).await;
    let card = section(&body, "portfolio");
    assert!(card.contains("It needs a domain before it can be published."));
    assert!(
        card.contains(r#"type="button" disabled aria-describedby="portfolio-where""#),
        "{card}"
    );
    assert!(!card.contains("/admin/portfolio/publish"), "{card}");
    let html_page = format!("/admin/posts/{id}/html");
    let body = show(&html_page).await;
    assert!(
        body.contains(r#"value="publish" disabled aria-describedby="publish-no-host""#),
        "{body}"
    );

    let reply = send("/admin/portfolio/preview", "").await;
    assert!(location(&reply).contains("/preview/"));
    let reply = send("/admin/portfolio/publish", &format!("&page={id}")).await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", reply.2);
    assert!(
        section(&reply.2, "portfolio")
            .contains("The portfolio needs a domain before it can be published."),
        "{}",
        reply.2
    );
    let fields = "&action=publish&title=Me&summary=&slug=&tags=&display_mode=full";
    send(&html_page, fields).await;
    assert_eq!(placement(&app, id).await.1, "draft");
}

/// Published, then the domain is taken away: said plainly, no link that
/// leads nowhere, and it can still be unpublished.
#[tokio::test]
async fn published_and_then_without_a_domain() {
    let app = split_app().await;
    let id = portfolio_post(&app, true).await;
    let cookie = signed_in(&app).await;
    let show = async |path: &str| {
        let headers: &[(&str, &[u8])] = &[("cookie", cookie.as_bytes())];
        get_with(&app, ADMIN, path, headers).await.2
    };
    let body = show(SCREEN).await;
    let card = section(&body, "portfolio");
    assert!(card.contains(">Published<"), "{card}");
    assert!(card.contains("There is no domain, so nobody can open it."));
    assert!(!card.contains("https://"), "{card}");
    assert!(card.contains("/admin/portfolio/preview"), "{card}");
    let ask = show("/admin/portfolio?delete").await;
    assert!(!ask.contains("stops opening"));
    let body = format!("_csrf={CSRF}&page={id}");
    let path = "/admin/portfolio/unpublish";
    location(&post_form_from(&app, ADMIN, path, &cookie, &body, &[], None).await);
    assert_eq!(placement(&app, id).await.1, "draft");
}
