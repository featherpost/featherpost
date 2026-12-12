//! Dashboard numbers (services::dashboard), against a real database.

use featherpost::db::{self, Db};
use featherpost::repo;
use featherpost::services::dashboard;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;
use jiff::Timestamp;
use jiff::tz::TimeZone;

struct Env {
    _dir: tempfile::TempDir,
    db: Db,
    user: User,
}

async fn env() -> Env {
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
    Env {
        _dir: dir,
        db,
        user,
    }
}

fn content() -> String {
    serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "Body"}]}
    ]})
    .to_string()
}

/// A saved draft with a title.
async fn draft(e: &Env, title: &str) -> i64 {
    let content = content();
    let d = Draft {
        title,
        summary: "",
        slug: None,
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    posts::create_with(&e.db, &e.user, &d).await.unwrap()
}

async fn published(e: &Env, title: &str) -> i64 {
    let id = draft(e, title).await;
    posts::publish(&e.db, &e.user, id).await.unwrap();
    id
}

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

async fn set(e: &Env, column: &str, id: i64, value: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE posts SET {column} = ? WHERE id = ?"
    )))
    .bind(value)
    .bind(id)
    .execute(&e.db.write)
    .await
    .unwrap();
}

async fn scheduled(e: &Env, title: &str, at: &str) -> i64 {
    let id = draft(e, title).await;
    posts::schedule(&e.db, &e.user, id, ts(at), ts("2026-12-01T00:00:00Z"))
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn overview_counts_by_status() {
    let e = env().await;
    for title in ["a", "b", "c"] {
        published(&e, title).await;
    }
    draft(&e, "d1").await;
    draft(&e, "d2").await;
    scheduled(&e, "s", "2027-01-01T00:00:00Z").await;
    let gone = published(&e, "gone").await;
    posts::trash(&e.db, &e.user, gone).await.unwrap();

    let o = dashboard::overview(
        &e.db,
        &e.user,
        &TimeZone::UTC,
        ts("2026-12-05T00:00:00Z"),
        None,
    )
    .await
    .unwrap();
    assert_eq!((o.published, o.drafts, o.scheduled, o.trash), (3, 2, 1, 1));
}

#[tokio::test]
async fn published_this_month_uses_site_time_zone() {
    let e = env().await;
    let id = published(&e, "edge").await;
    set(&e, "published_at", id, "2026-11-30T17:30:00.000Z").await;
    let now = ts("2026-12-05T00:00:00Z");

    let vn = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
    let o = dashboard::overview(&e.db, &e.user, &vn, now, None)
        .await
        .unwrap();
    assert_eq!(o.published_this_month, 1);

    let o = dashboard::overview(&e.db, &e.user, &TimeZone::UTC, now, None)
        .await
        .unwrap();
    assert_eq!(o.published_this_month, 0);
}

#[tokio::test]
async fn published_this_month_ignores_trashed_posts() {
    let e = env().await;
    published(&e, "kept").await;
    let gone = published(&e, "gone").await;
    posts::trash(&e.db, &e.user, gone).await.unwrap();
    let now = ts("2026-12-05T00:00:00Z");
    // Both were published "now"; pin them inside December 2026.
    sqlx::query("UPDATE posts SET published_at = '2026-12-02T00:00:00.000Z'")
        .execute(&e.db.write)
        .await
        .unwrap();

    let o = dashboard::overview(&e.db, &e.user, &TimeZone::UTC, now, None)
        .await
        .unwrap();
    assert_eq!((o.published, o.published_this_month, o.trash), (1, 1, 1));
}

/// Asuncion started daylight saving on 2023-10-01 at 00:00 (clocks went to
/// 01:00), so midnight on the first of that month does not exist. The month
/// still starts at the instant of the gap, 04:00 UTC.
#[tokio::test]
async fn month_start_in_a_zone_whose_midnight_is_skipped() {
    let e = env().await;
    let before = published(&e, "before").await;
    set(&e, "published_at", before, "2023-10-01T03:59:59.000Z").await;
    let after = published(&e, "after").await;
    set(&e, "published_at", after, "2023-10-01T04:00:00.000Z").await;

    let tz = TimeZone::get("America/Asuncion").unwrap();
    let o = dashboard::overview(&e.db, &e.user, &tz, ts("2023-10-15T12:00:00Z"), None)
        .await
        .unwrap();
    assert_eq!(o.published_this_month, 1);
}

#[tokio::test]
async fn next_scheduled_is_the_earliest() {
    let e = env().await;
    scheduled(&e, "later", "2027-03-01T00:00:00Z").await;
    scheduled(&e, "sooner", "2027-02-01T00:00:00Z").await;
    let trashed = scheduled(&e, "trashed", "2027-01-01T00:00:00Z").await;
    posts::trash(&e.db, &e.user, trashed).await.unwrap();

    let o = dashboard::overview(
        &e.db,
        &e.user,
        &TimeZone::UTC,
        ts("2026-12-05T00:00:00Z"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(o.scheduled, 2);
    assert_eq!(
        o.next_scheduled_at.as_deref(),
        Some("2027-02-01T00:00:00.000Z")
    );
}

#[tokio::test]
async fn recent_is_five_newest_without_trash() {
    let e = env().await;
    let mut ids = Vec::new();
    for n in 0..7 {
        let id = draft(&e, &format!("post {n}")).await;
        set(
            &e,
            "updated_at",
            id,
            &format!("2026-12-0{}T00:00:00.000Z", n + 1),
        )
        .await;
        ids.push(id);
    }
    let trashed = draft(&e, "trashed").await;
    set(&e, "updated_at", trashed, "2026-12-09T00:00:00.000Z").await;
    posts::trash(&e.db, &e.user, trashed).await.unwrap();
    // Trashing may change `updated_at`; pin it again so the trashed post would
    // be the newest if it were not excluded.
    set(&e, "updated_at", trashed, "2026-12-09T00:00:00.000Z").await;

    let o = dashboard::overview(
        &e.db,
        &e.user,
        &TimeZone::UTC,
        ts("2026-12-10T00:00:00Z"),
        None,
    )
    .await
    .unwrap();
    let got: Vec<i64> = o.recent.iter().map(|p| p.id).collect();
    let want: Vec<i64> = ids.iter().rev().take(5).copied().collect();
    assert_eq!(got, want);
}

#[tokio::test]
async fn empty_blog_overview() {
    let e = env().await;
    let o = dashboard::overview(
        &e.db,
        &e.user,
        &TimeZone::UTC,
        ts("2026-12-05T00:00:00Z"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (
            o.published,
            o.published_this_month,
            o.drafts,
            o.scheduled,
            o.trash
        ),
        (0, 0, 0, 0, 0)
    );
    assert_eq!(o.next_scheduled_at, None);
    assert!(o.recent.is_empty());
}
