//! The About page stays out of every post list, count and search, for the
//! public and for the admin; only managers of the blog see a replaced one.

mod common;

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::services::dashboard;
use featherpost::services::posts::{self, AdminFilter, AuthorFilter, Draft};
use featherpost::services::users::User;

const NORMAL: &str = "Normalpost zebra";

struct World {
    app: TestApp,
    admin: User,
    normal: i64,
    about: i64,
}

fn doc(text: &str) -> String {
    serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
    .to_string()
}

async fn user(app: &TestApp, name: &str) -> User {
    repo::users::find_by_username(&app.db.read, name)
        .await
        .unwrap()
        .unwrap()
}

/// A published ordinary post and an About page of `kind` (published or
/// not), both holding the word `zebra`.
async fn world(kind: &str, about_published: bool) -> World {
    let app = app_with(&[]).await;
    let about = about_post(&app, kind, about_published).await;
    let admin = user(&app, USERNAME).await;
    let normal = posts::create_with(
        &app.db,
        &admin,
        &Draft {
            title: NORMAL,
            summary: "",
            slug: Some("normal"),
            content_json: &doc("zebra"),
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::publish(&app.db, &admin, normal).await.unwrap();
    World {
        app,
        admin,
        normal,
        about,
    }
}

/// Give the page a slug behind the services' back, so that only its
/// placement can keep it out of a list.
async fn with_slug(w: &World) {
    sqlx::query("UPDATE posts SET slug = 'about-page' WHERE id = ?")
        .bind(w.about)
        .execute(&w.app.db.write)
        .await
        .unwrap();
}

fn ids<T>(items: &[T], id: impl Fn(&T) -> i64) -> Vec<i64> {
    items.iter().map(id).collect()
}

#[tokio::test]
async fn home_and_posts_pages() {
    for kind in ["text", "html"] {
        let w = world(kind, true).await;
        for path in ["/", "/posts"] {
            let (status, _, body) = get(&w.app, "localhost", path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(body.contains(NORMAL), "{kind} {path}");
            assert!(!body.contains(ABOUT_TITLE), "{kind} {path}");
        }
    }
}

#[tokio::test]
async fn post_count_and_paging() {
    for kind in ["text", "html"] {
        let w = world(kind, true).await;
        let page = posts::list_published(&w.app.db, 1, 1).await.unwrap();
        assert_eq!(page.total, 1, "{kind}");
        assert_eq!(ids(&page.items, |p| p.id), [w.normal]);
        let page = posts::list_published(&w.app.db, 2, 1).await.unwrap();
        assert!(page.items.is_empty());
    }
}

#[tokio::test]
async fn feed() {
    for kind in ["text", "html"] {
        let w = world(kind, true).await;
        with_slug(&w).await;
        let (status, _, body) = get(&w.app, "localhost", "/feed.xml").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(NORMAL), "{kind}");
        assert!(!body.contains(ABOUT_TITLE), "{kind}");
        let items = posts::latest_for_feed(&w.app.db, 20).await.unwrap();
        assert_eq!(ids(&items, |p| p.id), [w.normal]);
    }
}

#[tokio::test]
async fn feed_last_change() {
    let w = world("text", true).await;
    with_slug(&w).await;
    let before = posts::last_change(&w.app.db).await.unwrap();
    assert!(before.is_some());
    sqlx::query("UPDATE posts SET updated_at = '2999-01-01T00:00:00.000Z' WHERE id = ?")
        .bind(w.about)
        .execute(&w.app.db.write)
        .await
        .unwrap();
    assert_eq!(posts::last_change(&w.app.db).await.unwrap(), before);
}

#[tokio::test]
async fn sitemap_has_no_posts_entry() {
    let w = world("text", true).await;
    with_slug(&w).await;
    let (status, _, body) = get(&w.app, "localhost", "/sitemap.xml").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("/posts/normal"));
    assert!(!body.contains("/posts/about-page"));
    let entries = posts::sitemap_entries(&w.app.db).await.unwrap();
    assert_eq!(entries.len(), 1);
}

#[tokio::test]
async fn neighbours() {
    let w = world("text", true).await;
    with_slug(&w).await;
    let admin = &w.admin;
    let older = posts::create_with(
        &w.app.db,
        admin,
        &Draft {
            title: "Older",
            summary: "",
            slug: Some("older"),
            content_json: &doc("x"),
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::publish(&w.app.db, admin, older).await.unwrap();
    // Older (January) < the page (February) < the normal post (March).
    for (id, at) in [
        (older, "2026-01-01T00:00:00.000Z"),
        (w.about, "2026-02-01T00:00:00.000Z"),
        (w.normal, "2026-03-01T00:00:00.000Z"),
    ] {
        sqlx::query("UPDATE posts SET published_at = ? WHERE id = ?")
            .bind(at)
            .bind(id)
            .execute(&w.app.db.write)
            .await
            .unwrap();
    }
    let (prev, next) = posts::neighbours(&w.app.db, w.normal).await.unwrap();
    assert_eq!(prev.unwrap().slug, "older");
    assert!(next.is_none());
    let (prev, next) = posts::neighbours(&w.app.db, older).await.unwrap();
    assert!(prev.is_none());
    assert_eq!(next.unwrap().slug, "normal");
    // The page itself has no neighbours, even between two published posts.
    let (prev, next) = posts::neighbours(&w.app.db, w.about).await.unwrap();
    assert!(prev.is_none() && next.is_none());
}

#[tokio::test]
async fn tag_page_and_counts() {
    for kind in ["text", "html"] {
        let w = world(kind, true).await;
        sqlx::query("INSERT INTO tags (slug, name) VALUES ('zoo', 'Zoo')")
            .execute(&w.app.db.write)
            .await
            .unwrap();
        for id in [w.normal, w.about] {
            sqlx::query(
                "INSERT INTO post_tags (post_id, tag_id) VALUES (?, (SELECT id FROM tags WHERE slug = 'zoo'))",
            )
            .bind(id)
            .execute(&w.app.db.write)
            .await
            .unwrap();
        }
        let counts = featherpost::services::tags::published_with_counts(&w.app.db)
            .await
            .unwrap();
        assert_eq!(counts.len(), 1, "{kind}");
        assert_eq!(counts[0].count, 1, "{kind}");
        let (_, page) = posts::list_published_by_tag(&w.app.db, "zoo", 1, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(ids(&page.items, |p| p.id), [w.normal]);
        let (status, _, body) = get(&w.app, "localhost", "/tags/zoo").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(NORMAL));
        assert!(!body.contains(ABOUT_TITLE));
    }
}

#[tokio::test]
async fn public_search_and_total() {
    for kind in ["text", "html"] {
        let w = world(kind, true).await;
        let page = posts::search_published(&w.app.db, "zebra", 1, 10)
            .await
            .unwrap();
        assert_eq!(page.total, 1, "{kind}");
        assert_eq!(ids(&page.items, |p| p.id), [w.normal]);
        let (_, _, body) = get(&w.app, "localhost", "/search?q=zebra").await;
        // The matched word is highlighted, so look for the link instead.
        assert!(body.contains("/posts/normal"), "{kind}");
        assert!(!body.contains("Aboutpage"), "{kind}");
    }
}

#[tokio::test]
async fn admin_list_every_tab() {
    for kind in ["text", "html"] {
        for published in [true, false] {
            let w = world(kind, published).await;
            for (filter, expected) in [
                (AdminFilter::All, vec![w.normal]),
                (AdminFilter::Published, vec![w.normal]),
                (AdminFilter::Drafts, vec![]),
                (AdminFilter::Scheduled, vec![]),
                (AdminFilter::Trash, vec![]),
            ] {
                let page = posts::list_admin(&w.app.db, &w.admin, filter, AuthorFilter::Any, 1, 50)
                    .await
                    .unwrap();
                assert_eq!(page.total, expected.len() as i64, "{kind} {published}");
                assert_eq!(ids(&page.items, |p| p.id), expected, "{kind} {published}");
            }
        }
    }
}

#[tokio::test]
async fn admin_search_and_total() {
    for kind in ["text", "html"] {
        let w = world(kind, true).await;
        let page = posts::search_admin(&w.app.db, &w.admin, "zebra", AuthorFilter::Any, 1, 50)
            .await
            .unwrap();
        assert_eq!(page.total, 1, "{kind}");
        assert_eq!(ids(&page.items, |p| p.id), [w.normal]);
    }
}

fn now() -> jiff::Timestamp {
    "2026-12-05T00:00:00Z".parse().unwrap()
}

#[tokio::test]
async fn dashboard_counts_and_recent() {
    for published in [true, false] {
        let w = world("text", published).await;
        let o = dashboard::overview(&w.app.db, &w.admin, &jiff::tz::TimeZone::UTC, now(), None)
            .await
            .unwrap();
        assert_eq!(o.published, 1, "{published}");
        assert_eq!(o.drafts, 0, "{published}");
        assert_eq!(o.scheduled, 0);
        assert_eq!(o.trash, 0);
        assert_eq!(ids(&o.recent, |p| p.id), [w.normal]);
    }
}

#[tokio::test]
async fn member_post_count() {
    let w = world("text", true).await;
    let facts = featherpost::services::accounts::person_facts(&w.app.db, &w.admin, w.admin.id)
        .await
        .unwrap();
    assert_eq!(facts.post_count, 1);
}

/// Titled "About", the page would take the slug `about` if it were an
/// ordinary post. Readers find it at `/about` only.
#[tokio::test]
async fn published_page_has_no_posts_address() {
    let w = world("text", false).await;
    let draft = Draft {
        title: "About",
        summary: "",
        slug: Some("about-me"),
        content_json: &doc("zebra"),
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&w.app.db, &w.admin, w.about, &draft)
        .await
        .unwrap();
    posts::publish(&w.app.db, &w.admin, w.about).await.unwrap();
    let (status, _, _) = get(&w.app, "localhost", "/about").await;
    assert_eq!(status, StatusCode::OK);
    for path in ["/posts/about", "/posts/about-me"] {
        let (status, _, _) = get(&w.app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

/// Make the page a replaced one: placement `about_old`, in the trash.
async fn replace(w: &World) {
    sqlx::query(
        "UPDATE posts SET placement = 'about_old', deleted_at = '2026-03-01T00:00:00.000Z' \
         WHERE id = ?",
    )
    .bind(w.about)
    .execute(&w.app.db.write)
    .await
    .unwrap();
}

#[tokio::test]
async fn about_old_shows_in_trash_for_admin_only() {
    let w = world("text", true).await;
    replace(&w).await;
    signed_in_as(&w.app, "editor").await;
    let editor = user(&w.app, "editor@example.com").await;
    let tz = jiff::tz::TimeZone::UTC;

    let page = posts::list_admin(
        &w.app.db,
        &w.admin,
        AdminFilter::Trash,
        AuthorFilter::Any,
        1,
        50,
    )
    .await
    .unwrap();
    assert_eq!(ids(&page.items, |p| p.id), [w.about]);
    assert_eq!(page.total, 1);
    let o = dashboard::overview(&w.app.db, &w.admin, &tz, now(), None)
        .await
        .unwrap();
    assert_eq!(o.trash, 1);

    let page = posts::list_admin(
        &w.app.db,
        &editor,
        AdminFilter::Trash,
        AuthorFilter::Any,
        1,
        50,
    )
    .await
    .unwrap();
    assert!(page.items.is_empty());
    assert_eq!(page.total, 0);
    let o = dashboard::overview(&w.app.db, &editor, &tz, now(), None)
        .await
        .unwrap();
    assert_eq!(o.trash, 0);
    // Neither role sees it in the other tabs.
    for user in [&w.admin, &editor] {
        let page = posts::list_admin(&w.app.db, user, AdminFilter::All, AuthorFilter::Any, 1, 50)
            .await
            .unwrap();
        assert_eq!(ids(&page.items, |p| p.id), [w.normal]);
    }
}

#[tokio::test]
async fn used_in_hides_about_from_editor() {
    let w = world("text", true).await;
    signed_in_as(&w.app, "editor").await;
    let editor = user(&w.app, "editor@example.com").await;
    let mut conn = w.app.db.write.acquire().await.unwrap();
    let media = repo::media::insert_or_get(
        &mut conn,
        &repo::media::NewMedia {
            sha256: "abc",
            path: "ab/abc.png",
            mime: "image/png",
            size_bytes: 1,
            width: 1,
            height: 1,
            original_name: "a.png",
            uploaded_by: Some(w.admin.id),
            clean: true,
        },
    )
    .await
    .unwrap();
    drop(conn);
    for id in [w.normal, w.about] {
        sqlx::query("INSERT INTO post_media (post_id, media_id) VALUES (?, ?)")
            .bind(id)
            .bind(media)
            .execute(&w.app.db.write)
            .await
            .unwrap();
    }
    let used = |actor: Option<&User>| {
        let db = w.app.db.clone();
        let actor = actor.cloned();
        async move {
            featherpost::services::library::used_by(&db, actor.as_ref(), media, 10)
                .await
                .unwrap()
        }
    };
    let (posts, total) = used(Some(&editor)).await;
    assert_eq!((ids(&posts, |p| p.id), total), (vec![w.normal], 1));
    let (posts, total) = used(Some(&w.admin)).await;
    assert_eq!((posts.len(), total), (2, 2));
    let (posts, total) = used(None).await;
    assert_eq!((posts.len(), total), (2, 2));

    // A replaced page (`about_old`) is hidden from the editor as well.
    replace(&w).await;
    let (posts, total) = used(Some(&editor)).await;
    assert_eq!((ids(&posts, |p| p.id), total), (vec![w.normal], 1));
    let (posts, total) = used(Some(&w.admin)).await;
    assert_eq!((posts.len(), total), (2, 2));
}
