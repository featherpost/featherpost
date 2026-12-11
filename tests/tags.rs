//! Public tag queries (services::tags), against a real database.

use featherpost::db;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::{tags, users::User};

async fn env() -> (tempfile::TempDir, db::Db, User) {
    let dir = tempfile::tempdir().unwrap();
    let db = db::open(&dir.path().join("t.db"), &dir.path().join("b"))
        .await
        .unwrap();
    let id = repo::users::insert(&db.write, "a@example.com", "A", None)
        .await
        .unwrap();
    let user = repo::users::find_by_id(&db.read, id)
        .await
        .unwrap()
        .unwrap();
    (dir, db, user)
}

async fn post(db: &db::Db, user: &User, title: &str, tag_names: &[&str], publish: bool) -> i64 {
    let id = posts::create(db, user).await.unwrap();
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "x"}]}
    ]})
    .to_string();
    let draft = Draft {
        title,
        summary: "",
        slug: None,
        content_json: &content,
        tags: tag_names,
        cover_media_id: None,
    };
    posts::save(db, user, id, &draft).await.unwrap();
    if publish {
        posts::publish(db, user, id).await.unwrap();
    }
    id
}

#[tokio::test]
async fn tag_counts_ignore_unpublished() {
    let (_dir, db, user) = env().await;
    post(&db, &user, "A", &["Rust", "Go"], true).await;
    post(&db, &user, "B", &["Rust", "Draft only"], false).await;
    let trashed = post(&db, &user, "C", &["Rust", "Trashed only"], true).await;
    posts::trash(&db, &user, trashed).await.unwrap();
    post(&db, &user, "D", &["Rust"], true).await;

    let counts = tags::published_with_counts(&db).await.unwrap();
    let got: Vec<_> = counts
        .iter()
        .map(|t| (t.name.as_str(), t.slug.as_str(), t.count))
        .collect();
    assert_eq!(got, [("Rust", "rust", 2), ("Go", "go", 1)]);
}

#[tokio::test]
async fn tag_counts_break_ties_by_name() {
    let (_dir, db, user) = env().await;
    post(&db, &user, "A", &["beta", "Alpha"], true).await;
    let names: Vec<_> = tags::published_with_counts(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, ["Alpha", "beta"]);
}
