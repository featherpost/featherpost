//! A post's cover image: chosen in the editor (or the library without
//! JavaScript), stored with the save, counted as a use of the image, shown
//! by the theme above the title and in lists, and given to `og:image`.

mod common;

use common::*;
use featherpost::jobs::media_variants::run_once;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::library::{self, LibraryError};
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;
use featherpost::services::variants::DecodeBudget;
use image::ImageEncoder;
use sha2::Digest;

const BLOG: &str = "blog.example.com";
const LOCAL: &str = "localhost";

fn jpeg(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, seed])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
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

/// Store a `w` × `h` JPEG as a clean upload with `alt`; returns (id, path).
async fn store(app: &TestApp, w: u32, h: u32, alt: &str) -> (i64, String) {
    let bytes = jpeg(w, h, (w % 251) as u8);
    let sha = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let path = format!("{}/{sha}.jpg", &sha[..2]);
    let file = data_dir(app).join("media").join(&path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, &bytes).unwrap();
    let mut conn = app.db.write.acquire().await.unwrap();
    let id = repo::media::insert_or_get(
        &mut conn,
        &repo::media::NewMedia {
            sha256: &sha,
            path: &path,
            mime: "image/jpeg",
            size_bytes: bytes.len() as i64,
            width: w as i64,
            height: h as i64,
            original_name: "cover.jpg",
            uploaded_by: None,
            clean: true,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE media SET alt = ? WHERE id = ?")
        .bind(alt)
        .bind(id)
        .execute(&mut *conn)
        .await
        .unwrap();
    (id, path)
}

/// Make the variants of every waiting image.
async fn work(app: &TestApp) {
    while run_once(
        &app.db,
        &data_dir(app).join("media"),
        DecodeBudget::default(),
        app.state.pages.as_ref(),
    )
    .await
    {}
}

fn draft<'a>(title: &'a str, content: &'a str, cover: Option<i64>) -> Draft<'a> {
    Draft {
        title,
        summary: "",
        slug: None,
        content_json: content,
        tags: &[],
        cover_media_id: cover,
    }
}

const EMPTY_DOC: &str = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Words."}]}]}"#;

async fn cover_of(app: &TestApp, id: i64) -> Option<i64> {
    repo::posts::find(&app.db.read, id)
        .await
        .unwrap()
        .unwrap()
        .cover_media_id
}

async fn refs(app: &TestApp, post_id: i64) -> Vec<i64> {
    sqlx::query_scalar("SELECT media_id FROM post_media WHERE post_id = ? ORDER BY media_id")
        .bind(post_id)
        .fetch_all(&app.db.read)
        .await
        .unwrap()
}

async fn audits(app: &TestApp, action: &str) -> Vec<(String, serde_json::Value)> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT target, detail FROM audit_log WHERE action = ? ORDER BY id")
            .bind(action)
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    rows.into_iter()
        .map(|(t, d)| (t, serde_json::from_str(&d).unwrap()))
        .collect()
}

#[tokio::test]
async fn a_save_with_a_cover_stores_it_as_a_use_of_the_image() {
    let app = app_with(&[]).await;
    let user = user(&app).await;
    let (media, _) = store(&app, 800, 600, "").await;
    let id = posts::create_with(&app.db, &user, &draft("Covered", EMPTY_DOC, Some(media)))
        .await
        .unwrap();
    assert_eq!(cover_of(&app, id).await, Some(media));
    assert_eq!(refs(&app, id).await, [media]);
    let audit = audits(&app, "post.meta_saved").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].0, format!("post:{id}"));
    assert_eq!(audit[0].1["cover_media_id"], media);

    // Saving again with the same cover changes nothing and audits nothing.
    posts::save(
        &app.db,
        &user,
        id,
        &draft("Covered", EMPTY_DOC, Some(media)),
    )
    .await
    .unwrap();
    assert_eq!(audits(&app, "post.meta_saved").await.len(), 1);

    // Restoring an old revision keeps the cover.
    let first = posts::revisions(&app.db, &admin_reader(), id)
        .await
        .unwrap()
        .last()
        .unwrap()
        .id;
    posts::restore_revision(&app.db, &user, id, first)
        .await
        .unwrap();
    assert_eq!(cover_of(&app, id).await, Some(media));
}

#[tokio::test]
async fn an_unknown_cover_is_refused_and_nothing_is_saved() {
    let app = app_with(&[]).await;
    let user = user(&app).await;
    let id = posts::create_with(&app.db, &user, &draft("Plain", EMPTY_DOC, None))
        .await
        .unwrap();
    let before = posts::revisions(&app.db, &admin_reader(), id)
        .await
        .unwrap()
        .len();
    let err = posts::save(&app.db, &user, id, &draft("Plain", EMPTY_DOC, Some(9999)))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ServiceError::InvalidInput("error.post_cover")),
        "{err:?}"
    );
    assert_eq!(
        posts::revisions(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .len(),
        before
    );
    assert_eq!(cover_of(&app, id).await, None);
    let err = posts::set_cover(&app.db, &user, id, Some(9999))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ServiceError::InvalidInput("error.post_cover")
    ));
}

#[tokio::test]
async fn removing_the_cover_keeps_the_reference() {
    let app = app_with(&[]).await;
    let user = user(&app).await;
    let (media, _) = store(&app, 800, 600, "").await;
    let id = posts::create_with(&app.db, &user, &draft("Covered", EMPTY_DOC, Some(media)))
        .await
        .unwrap();
    posts::save(&app.db, &user, id, &draft("Covered", EMPTY_DOC, None))
        .await
        .unwrap();
    assert_eq!(cover_of(&app, id).await, None);
    assert_eq!(refs(&app, id).await, [media]);
    let audit = audits(&app, "post.meta_saved").await;
    assert_eq!(audit.len(), 2);
    assert!(audit[1].1["cover_media_id"].is_null());
}

#[tokio::test]
async fn a_cover_in_use_cannot_be_deleted_and_a_purge_releases_it() {
    let app = app_with(&[]).await;
    let user = user(&app).await;
    let (media, path) = store(&app, 800, 600, "").await;
    let id = posts::create_with(&app.db, &user, &draft("Covered", EMPTY_DOC, Some(media)))
        .await
        .unwrap();
    let media_dir = data_dir(&app).join("media");
    let err = library::delete(&app.db, &media_dir, &user, media)
        .await
        .unwrap_err();
    assert!(matches!(err, LibraryError::InUse), "{err:?}");
    // Still the cover after the post loses it: the reference stays.
    posts::set_cover(&app.db, &user, id, None).await.unwrap();
    let err = library::delete(&app.db, &media_dir, &user, media)
        .await
        .unwrap_err();
    assert!(matches!(err, LibraryError::InUse), "{err:?}");

    // Purging a post that has a cover deletes it with its unused images.
    posts::set_cover(&app.db, &user, id, Some(media))
        .await
        .unwrap();
    posts::trash(&app.db, &user, id).await.unwrap();
    posts::purge(
        &app.db,
        &data_dir(&app).join("pages"),
        &media_dir,
        &user,
        id,
    )
    .await
    .unwrap();
    assert!(!repo::media::exists(&app.db.read, media).await.unwrap());
    assert!(!media_dir.join(&path).exists());
}

/// A published text post with a cover in single mode; returns the
/// cover's path.
async fn published_with_cover(app: &TestApp, w: u32, h: u32) -> String {
    let user = user(app).await;
    let (media, path) = store(app, w, h, "Hồ <Gươm>").await;
    work(app).await;
    let id = posts::create_with(&app.db, &user, &draft("Covered", EMPTY_DOC, Some(media)))
        .await
        .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    path
}

#[tokio::test]
async fn the_post_page_shows_the_cover_above_the_title_and_in_og_image() {
    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)]).await;
    let path = published_with_cover(&app, 3000, 2000).await;
    let stem = path.strip_suffix(".jpg").unwrap();
    let (status, _, page) = get(&app, BLOG, "/posts/covered").await;
    assert_eq!(status, 200, "{page}");
    let img = format!(
        r#"<img class="post-cover" src="/media/{path}" alt="Hồ &lt;Gươm&gt;" width="3000" height="2000" srcset="/media/{stem}-640.webp 640w, /media/{stem}-1280.webp 1280w, /media/{stem}-1920.webp 1920w, /media/{path} 3000w" sizes="(max-width: 760px) 100vw, 760px" loading="eager" fetchpriority="high" decoding="async">"#
    );
    let at = page.find(&img).unwrap_or_else(|| panic!("{page}"));
    assert!(at < page.find("<h1").unwrap(), "cover above the title");
    assert!(
        page.contains(&format!(
            r#"<meta property="og:image" content="https://{BLOG}/media/{stem}-1280.webp">"#
        )),
        "{page}"
    );

    // The front page's lead post shows its cover first.
    let (_, _, home) = get(&app, BLOG, "/").await;
    assert!(
        home.contains(&format!(
            r#"<img class="lead-cover" src="/media/{path}" alt="" width="3000" height="2000" srcset="/media/{stem}-640.webp 640w, "#
        )),
        "{home}"
    );
    assert!(
        home.contains(r#"sizes="(max-width: 760px) 100vw, 760px" loading="eager" fetchpriority="high" decoding="async">"#),
        "{home}"
    );

    // Lists show a small cover, loaded lazily.
    let (_, _, list) = get(&app, BLOG, "/posts").await;
    assert!(
        list.contains(&format!(
            r#"<img class="post-row-cover" src="/media/{path}" alt="" width="3000" height="2000" srcset="/media/{stem}-640.webp 640w, "#
        )),
        "{list}"
    );
    assert!(
        list.contains(r#" 3000w" sizes="160px" loading="lazy" decoding="async">"#),
        "{list}"
    );
}

#[tokio::test]
async fn a_small_cover_has_no_srcset_and_og_image_is_the_original() {
    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)]).await;
    let path = published_with_cover(&app, 400, 300).await;
    let (_, _, page) = get(&app, BLOG, "/posts/covered").await;
    assert!(
        page.contains(&format!(
            r#"<img class="post-cover" src="/media/{path}" alt="Hồ &lt;Gươm&gt;" width="400" height="300" loading="eager" fetchpriority="high" decoding="async">"#
        )),
        "{page}"
    );
    assert!(
        page.contains(&format!(
            r#"<meta property="og:image" content="https://{BLOG}/media/{path}">"#
        )),
        "{page}"
    );
    let (_, _, list) = get(&app, BLOG, "/posts").await;
    assert!(list.contains(&format!(r#"src="/media/{path}""#)), "{list}");
}

#[tokio::test]
async fn a_post_without_a_cover_has_no_og_image() {
    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)]).await;
    let user = user(&app).await;
    let id = posts::create_with(&app.db, &user, &draft("Bare", EMPTY_DOC, None))
        .await
        .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    let (_, _, page) = get(&app, BLOG, "/posts/bare").await;
    assert!(!page.contains("og:image"), "{page}");
    assert!(!page.contains("post-cover"), "{page}");
}

fn form(fields: &[(&str, &str)]) -> String {
    let mut pairs: Vec<(&str, &str)> = vec![("_csrf", CSRF)];
    pairs.extend_from_slice(fields);
    serde_urlencoded::to_string(&pairs).unwrap()
}

#[tokio::test]
async fn the_editor_saves_shows_and_removes_the_cover() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = user(&app).await;
    let (media, path) = store(&app, 800, 600, "").await;
    let id = posts::create_with(&app.db, &user, &draft("Post", EMPTY_DOC, None))
        .await
        .unwrap();
    let edit = format!("/admin/posts/{id}/edit");
    let (_, _, body) = get_with(&app, LOCAL, &edit, &[("cookie", cookie.as_bytes())]).await;
    assert!(body.contains("Cover image"), "{body}");
    assert!(body.contains("Choose a cover image"), "{body}");
    assert!(
        body.contains(&format!(r#"href="/admin/media?pick=post:{id}""#)),
        "{body}"
    );
    assert!(body.contains(r#"name="cover_media_id" value="""#), "{body}");
    // The slot and "Change" need JavaScript: hidden until it shows them.
    assert!(
        body.contains(r#"<button class="cover-slot" type="button" id="cover-slot" hidden"#),
        "{body}"
    );
    assert!(body.contains(r#"id="cover-change" hidden>"#), "{body}");

    let media_s = media.to_string();
    let (status, headers, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}"),
        &cookie,
        &form(&[
            ("title", "Post"),
            ("action", "save"),
            ("cover_media_id", &media_s),
        ]),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert!(headers["location"].starts_with(&edit));
    assert_eq!(cover_of(&app, id).await, Some(media));
    let (_, _, body) = get_with(&app, LOCAL, &edit, &[("cookie", cookie.as_bytes())]).await;
    assert!(
        body.contains(&format!(r#"name="cover_media_id" value="{media}""#)),
        "{body}"
    );
    assert!(body.contains(&format!(r#"src="/media/{path}""#)), "{body}");
    assert!(body.contains("Change"), "{body}");
    assert!(body.contains("Remove cover"), "{body}");

    // An unknown image: the editor comes back with the message by the field.
    let (status, _, body) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}"),
        &cookie,
        &form(&[
            ("title", "Post"),
            ("action", "save"),
            ("cover_media_id", "9999"),
        ]),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains(r#"id="cover-error""#), "{body}");
    assert!(
        body.contains("The chosen cover image is no longer in the library."),
        "{body}"
    );
    assert_eq!(cover_of(&app, id).await, Some(media));

    // An empty field removes it.
    let (status, _, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}"),
        &cookie,
        &form(&[
            ("title", "Post"),
            ("action", "save"),
            ("cover_media_id", ""),
        ]),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(cover_of(&app, id).await, None);
}

#[tokio::test]
async fn without_javascript_the_library_chooses_the_cover() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = user(&app).await;
    let (media, _) = store(&app, 800, 600, "").await;
    let id = posts::create_with(&app.db, &user, &draft("Post", EMPTY_DOC, None))
        .await
        .unwrap();
    let (status, _, body) = get_with(
        &app,
        LOCAL,
        &format!("/admin/media?pick=post:{id}"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains(&format!(r#"action="/admin/posts/{id}/cover""#)),
        "{body}"
    );
    assert!(
        body.contains(&format!(r#"name="media_id" value="{media}""#)),
        "{body}"
    );
    assert!(
        body.contains(&format!(r#"href="/admin/posts/{id}/edit""#)),
        "a way back: {body}"
    );

    let media_s = media.to_string();
    let (status, headers, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}/cover"),
        &cookie,
        &form(&[("media_id", &media_s)]),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        format!("/admin/posts/{id}/edit?saved=cover")
    );
    assert_eq!(cover_of(&app, id).await, Some(media));

    // Without the CSRF field nothing changes.
    let (status, _, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}/cover"),
        &cookie,
        "media_id=",
        &[],
        None,
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(cover_of(&app, id).await, Some(media));

    // An empty choice removes it; an unknown one is refused.
    let (status, _, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}/cover"),
        &cookie,
        &form(&[("media_id", "")]),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(cover_of(&app, id).await, None);
    let (status, _, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}/cover"),
        &cookie,
        &form(&[("media_id", "9999")]),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 422);

    // A pick for a post that does not exist is an ordinary library page.
    let (status, _, body) = get_with(
        &app,
        LOCAL,
        "/admin/media?pick=post:777",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, 200);
    assert!(!body.contains("/cover\""), "{body}");
}

#[tokio::test]
async fn an_upload_while_choosing_stays_in_the_choice_and_html_posts_go_back_home() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = user(&app).await;
    let id = posts::create_with(&app.db, &user, &draft("Post", EMPTY_DOC, None))
        .await
        .unwrap();
    let (_, _, body) = get_with(
        &app,
        LOCAL,
        &format!("/admin/media?pick=post:{id}"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert!(
        body.contains(&format!(r#"action="/admin/media?pick=post:{id}" enctype"#)),
        "{body}"
    );
    let (status, headers, _) = post_multipart(
        &app,
        LOCAL,
        &format!("/admin/media?pick=post:{id}"),
        &cookie,
        Some(CSRF),
        "new.jpg",
        &jpeg(300, 200, 9),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        format!("/admin/media?pick=post%3A{id}")
    );

    // An HTML post's cover form returns to the HTML post's page.
    let (media, _) = store(&app, 800, 600, "").await;
    let page = b"<!doctype html><html><head><title>T</title></head><body>x</body></html>";
    let html_id = featherpost::services::html_posts::create(
        &app.state.html_parts(),
        &user,
        "demo.html",
        axum::body::Bytes::from_static(page),
        featherpost::services::staging::upload_permit().await,
    )
    .await
    .unwrap();
    let media_s = media.to_string();
    let (status, headers, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{html_id}/cover"),
        &cookie,
        &form(&[("media_id", &media_s)]),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        format!("/admin/posts/{html_id}/html?saved=cover")
    );
    assert_eq!(cover_of(&app, html_id).await, Some(media));
    let (_, _, page) = get_with(
        &app,
        LOCAL,
        &format!("/admin/posts/{html_id}/html?saved=cover"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert!(page.contains("Cover image saved."), "{page}");
}

#[tokio::test]
async fn a_stale_editor_tab_keeps_a_cover_set_elsewhere() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = user(&app).await;
    let (first, _) = store(&app, 800, 600, "").await;
    let (second, _) = store(&app, 640, 480, "").await;
    let id = posts::create_with(&app.db, &user, &draft("Post", EMPTY_DOC, None))
        .await
        .unwrap();
    let edit = format!("/admin/posts/{id}/edit");
    // The tab loads the post without a cover: the field says so twice.
    let (_, _, body) = get_with(&app, LOCAL, &edit, &[("cookie", cookie.as_bytes())]).await;
    assert!(body.contains(r#"name="cover_loaded" value="""#), "{body}");

    // Meanwhile the library's choose page sets one.
    posts::set_cover(&app.db, &user, id, Some(first))
        .await
        .unwrap();

    // The stale tab saves without touching the cover: it stays.
    let save = |cover: &str, loaded: &str| {
        form(&[
            ("title", "Post"),
            ("action", "save"),
            ("cover_media_id", cover),
            ("cover_loaded", loaded),
        ])
    };
    let (status, _, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}"),
        &cookie,
        &save("", ""),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(cover_of(&app, id).await, Some(first));

    // A tab that changed the cover still sets it, removing too.
    let second_s = second.to_string();
    let (status, _, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}"),
        &cookie,
        &save(&second_s, ""),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(cover_of(&app, id).await, Some(second));
    let (_, _, body) = get_with(&app, LOCAL, &edit, &[("cookie", cookie.as_bytes())]).await;
    assert!(
        body.contains(&format!(r#"name="cover_loaded" value="{second}""#)),
        "{body}"
    );
    let (status, _, _) = post_form_from(
        &app,
        LOCAL,
        &format!("/admin/posts/{id}"),
        &cookie,
        &save("", &second_s),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(cover_of(&app, id).await, None);
}
