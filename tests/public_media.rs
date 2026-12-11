//! Responsive images on the public site: width, height and srcset on the
//! images of text posts (published page and preview), not in feeds, not in
//! HTML posts.

mod common;

use axum::body::Bytes;
use common::*;
use featherpost::jobs::media_variants::run_once;
use featherpost::repo;
use featherpost::security::preview::sign;
use featherpost::services::html_posts;
use featherpost::services::posts::{self, Draft};
use featherpost::services::staging;
use featherpost::services::users::User;
use featherpost::services::variants::DecodeBudget;
use image::ImageEncoder;
use sha2::Digest;

const BLOG: &str = "blog.example.com";
const SIZES: &str = r#"sizes="(max-width: 760px) 100vw, 760px" decoding="async""#;

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

async fn app() -> TestApp {
    app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)]).await
}

async fn user(app: &TestApp) -> User {
    if repo::users::count(&app.db.read).await.unwrap() == 0 {
        featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
            .await
            .unwrap();
    }
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

/// Store a `w` × `h` JPEG as a clean upload; returns its path.
async fn store(app: &TestApp, w: u32, h: u32) -> String {
    let bytes = jpeg(w, h);
    let sha = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let path = format!("{}/{sha}.jpg", &sha[..2]);
    let file = data_dir(app).join("media").join(&path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, &bytes).unwrap();
    let mut conn = app.db.write.acquire().await.unwrap();
    repo::media::insert_or_get(
        &mut conn,
        &repo::media::NewMedia {
            sha256: &sha,
            path: &path,
            mime: "image/jpeg",
            size_bytes: bytes.len() as i64,
            width: w as i64,
            height: h as i64,
            original_name: "p.jpg",
            uploaded_by: None,
            clean: true,
        },
    )
    .await
    .unwrap();
    path
}

async fn work(app: &TestApp) {
    assert!(
        run_once(
            &app.db,
            &data_dir(app).join("media"),
            DecodeBudget::default(),
            app.state.pages.as_ref()
        )
        .await
    );
}

/// A post with one media image; returns its ID.
async fn post_with(app: &TestApp, title: &str, path: &str, publish: bool) -> i64 {
    let user = user(app).await;
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "image", "attrs": {"src": format!("/media/{path}"), "alt": "pic"}}
    ]})
    .to_string();
    let id = posts::create_with(
        &app.db,
        &user,
        &Draft {
            title,
            summary: "",
            slug: None,
            content_json: &content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    if publish {
        posts::publish(&app.db, &user, id).await.unwrap();
    }
    app.state.pages.clear();
    id
}

fn expected(path: &str) -> String {
    let stem = path.strip_suffix(".jpg").unwrap();
    format!(
        r#"<img src="/media/{path}" width="3000" height="2000" srcset="/media/{stem}-640.webp 640w, /media/{stem}-1280.webp 1280w, /media/{stem}-1920.webp 1920w, /media/{path} 3000w" {SIZES} alt="pic" loading="lazy">"#
    )
}

#[tokio::test]
async fn the_post_page_and_the_preview_show_srcset_after_processing() {
    let app = app().await;
    let path = store(&app, 3000, 2000).await;
    let id = post_with(&app, "Wide", &path, true).await;
    let (_, _, page) = get(&app, BLOG, "/posts/wide").await;
    // Not processed yet: size only.
    assert!(
        page.contains(&format!(
            r#"<img src="/media/{path}" width="3000" height="2000" alt="pic" loading="lazy">"#
        )),
        "{page}"
    );
    assert!(!page.contains("srcset"));

    work(&app).await;
    let (_, _, page) = get(&app, BLOG, "/posts/wide").await;
    assert!(page.contains(&expected(&path)), "{page}");

    let token = sign(
        &app.state.preview_key,
        id,
        jiff::Timestamp::now().as_second() + 600,
    );
    let (status, _, preview) = get(&app, BLOG, &format!("/preview/{token}")).await;
    assert_eq!(status, 200, "{preview}");
    assert!(preview.contains(&expected(&path)), "{preview}");
}

#[tokio::test]
async fn an_image_without_variants_gets_width_and_height_only() {
    let app = app().await;
    let path = store(&app, 300, 200).await;
    post_with(&app, "Small", &path, true).await;
    work(&app).await;
    let (_, _, page) = get(&app, BLOG, "/posts/small").await;
    assert!(
        page.contains(&format!(
            r#"<img src="/media/{path}" width="300" height="200" alt="pic" loading="lazy">"#
        )),
        "{page}"
    );
    assert!(!page.contains("srcset"));
}

#[tokio::test]
async fn a_feed_item_keeps_its_plain_image() {
    let app = app().await;
    let path = store(&app, 3000, 2000).await;
    post_with(&app, "Wide", &path, true).await;
    work(&app).await;
    let (_, _, xml) = get(&app, BLOG, "/feed.xml").await;
    assert!(
        xml.contains(&format!(
            r#"<img src="https://{BLOG}/media/{path}" alt="pic" loading="lazy">"#
        )),
        "{xml}"
    );
    for word in ["srcset", "width=", "height=", "sizes="] {
        assert!(!xml.contains(word), "{word} in {xml}");
    }
}

#[tokio::test]
async fn an_html_post_is_left_byte_for_byte() {
    let app = app().await;
    let path = store(&app, 3000, 2000).await;
    work(&app).await;
    let img = format!(r#"<img src="/media/{path}">"#);
    let page =
        format!("<!doctype html><html><head><title>T</title></head><body>{img}</body></html>");
    let user = user(&app).await;
    let id = html_posts::create(
        &app.state.html_parts(),
        &user,
        "demo.html",
        Bytes::from(page.clone()),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    let (_, _, framed) = get(&app, BLOG, &format!("/p/{id}/v1/index.html")).await;
    assert!(framed.contains(&img), "{framed}");
    assert!(!framed.contains("srcset"), "{framed}");
}
