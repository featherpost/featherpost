//! The About page's service: what its screen reads, and starting it blank.

mod common;

use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::about;
use featherpost::services::users::User;

async fn admin(app: &TestApp) -> User {
    signed_in(app).await;
    user(app, USERNAME).await
}

async fn user(app: &TestApp, name: &str) -> User {
    repo::users::find_by_username(&app.db.read, name)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn overview_names_the_content() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let parts = app.state.about_parts();
    let empty = about::overview(&parts, &admin).await.unwrap();
    assert!(empty.content.is_none());

    let id = about_post(&app, "text", false).await;
    let content = about::overview(&parts, &admin)
        .await
        .unwrap()
        .content
        .unwrap();
    assert_eq!((content.post_id, content.kind.as_str()), (id, "text"));
    assert_eq!(content.title, ABOUT_TITLE);
    assert!(!content.published);
    assert!(content.source_name.is_none() && content.version.is_none());

    // The upload's name stands while the upload's revision is current.
    let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
    repo::about::set_source(&app.db.write, Some("cv.md"), post.current_revision_id)
        .await
        .unwrap();
    let content = about::overview(&parts, &admin)
        .await
        .unwrap()
        .content
        .unwrap();
    assert_eq!(content.source_name.as_deref(), Some("cv.md"));
    repo::about::set_source(&app.db.write, Some("cv.md"), Some(999_999))
        .await
        .unwrap();
    let content = about::overview(&parts, &admin)
        .await
        .unwrap()
        .content
        .unwrap();
    assert!(content.source_name.is_none());
}

#[tokio::test]
async fn overview_of_an_html_page_has_version_and_size() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    about_post(&app, "html", true).await;
    let content = about::overview(&app.state.about_parts(), &admin)
        .await
        .unwrap()
        .content
        .unwrap();
    assert_eq!(content.kind, "html");
    assert!(content.published);
    assert_eq!(
        (content.version, content.size_bytes, content.file_count),
        (Some(1), Some(10), Some(1))
    );
}

#[tokio::test]
async fn start_blank_makes_one_empty_text_draft() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let parts = app.state.about_parts();
    let (a, b) = tokio::join!(
        about::start_blank(&parts, &admin),
        about::start_blank(&parts, &admin)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a, b);
    let post = repo::about::find_post(&app.db.read).await.unwrap().unwrap();
    assert_eq!(post.id, a);
    assert_eq!(
        (post.kind.as_str(), post.status.as_str()),
        ("text", "draft")
    );
    assert!(post.slug.is_none() && post.current_revision_id.is_some());
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(about::start_blank(&parts, &admin).await.unwrap(), a);
}

#[tokio::test]
async fn editor_is_not_found() {
    let app = app_with(&[]).await;
    about_post(&app, "text", true).await;
    signed_in_as(&app, "editor").await;
    let editor = user(&app, "editor@example.com").await;
    let parts = app.state.about_parts();
    assert!(matches!(
        about::overview(&parts, &editor).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        about::start_blank(&parts, &editor).await,
        Err(ServiceError::NotFound)
    ));
}
