//! Rules of the post core (services::posts), against a real database.

use featherpost::db::{self, Db};
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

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

fn doc_with(text: &str) -> String {
    serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
    .to_string()
}

fn draft<'a>(title: &'a str, content: &'a str, tags: &'a [&'a str]) -> Draft<'a> {
    Draft {
        title,
        summary: "",
        slug: None,
        content_json: content,
        tags,
        cover_media_id: None,
    }
}

async fn saved(e: &Env, title: &str, text: &str) -> i64 {
    let id = posts::create(&e.db, &e.user).await.unwrap();
    posts::save(&e.db, &e.user, id, &draft(title, &doc_with(text), &[]))
        .await
        .unwrap();
    id
}

async fn post(e: &Env, id: i64) -> posts::Post {
    repo::posts::find(&e.db.read, id).await.unwrap().unwrap()
}

#[tokio::test]
async fn create_makes_empty_draft() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    let p = post(&e, id).await;
    assert_eq!(
        (p.status.as_str(), p.title.as_str(), p.slug),
        ("draft", "", None)
    );
    assert_eq!(posts::revisions(&e.db, &e.user, id).await.unwrap().len(), 1);
    let ed = posts::get_for_edit(&e.db, &e.user, id).await.unwrap();
    assert_eq!(Some(ed.revision.id), ed.post.current_revision_id);
    assert!(ed.autosave.is_none());
    assert!(matches!(
        posts::get_for_edit(&e.db, &e.user, id + 1).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn save_sets_slug_from_title_and_renders() {
    let e = env().await;
    let id = saved(&e, "Đường về nhà", "Xin chào").await;
    let ed = posts::get_for_edit(&e.db, &e.user, id).await.unwrap();
    assert_eq!(ed.post.slug.as_deref(), Some("duong-ve-nha"));
    assert_eq!(ed.post.title, "Đường về nhà");
    assert_eq!(ed.revision.body_html, "<p>Xin chào</p>");
    assert_eq!(ed.revision.body_text, "Xin chào");
    assert_eq!(posts::revisions(&e.db, &e.user, id).await.unwrap().len(), 2);
    // A later title change keeps the slug.
    posts::save(&e.db, &e.user, id, &draft("Khác", &doc_with("x"), &[]))
        .await
        .unwrap();
    assert_eq!(post(&e, id).await.slug.as_deref(), Some("duong-ve-nha"));
}

#[tokio::test]
async fn untitled_draft_keeps_null_slug() {
    let e = env().await;
    let id = saved(&e, "", "x").await;
    assert!(post(&e, id).await.slug.is_none());
    let other = saved(&e, "  ", "x").await;
    assert!(post(&e, other).await.slug.is_none());
}

#[tokio::test]
async fn slug_collision_gets_suffix() {
    let e = env().await;
    let a = saved(&e, "Đường về nhà", "x").await;
    let b = saved(&e, "Duong ve nha", "x").await;
    let c = saved(&e, "Đường về nhà", "x").await;
    assert_eq!(post(&e, a).await.slug.as_deref(), Some("duong-ve-nha"));
    assert_eq!(post(&e, b).await.slug.as_deref(), Some("duong-ve-nha-2"));
    assert_eq!(post(&e, c).await.slug.as_deref(), Some("duong-ve-nha-3"));
}

#[tokio::test]
async fn explicit_slug() {
    let e = env().await;
    let a = saved(&e, "A", "x").await;
    let b = posts::create(&e.db, &e.user).await.unwrap();
    let content = doc_with("x");
    let mut d = draft("B", &content, &[]);
    d.slug = Some("a");
    assert!(matches!(
        posts::save(&e.db, &e.user, b, &d).await,
        Err(ServiceError::Conflict("slug_taken"))
    ));
    d.slug = Some("my-own");
    posts::save(&e.db, &e.user, b, &d).await.unwrap();
    assert_eq!(post(&e, b).await.slug.as_deref(), Some("my-own"));
    // Saving a post with its own slug is not a conflict.
    let mut own = draft("A", &content, &[]);
    own.slug = Some("a");
    posts::save(&e.db, &e.user, a, &own).await.unwrap();
}

#[tokio::test]
async fn invalid_inputs() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    let content = doc_with("x");
    let long_title = "t".repeat(201);
    let check =
        async |d: Draft<'_>, key: &'static str| match posts::save(&e.db, &e.user, id, &d).await {
            Err(ServiceError::InvalidInput(k)) => assert_eq!(k, key),
            other => panic!("{key}: {other:?}"),
        };
    check(draft(&long_title, &content, &[]), "error.post_title").await;
    let long_summary = "s".repeat(301);
    check(
        Draft {
            summary: &long_summary,
            ..draft("t", &content, &[])
        },
        "error.post_summary",
    )
    .await;
    check(
        Draft {
            slug: Some("Bad Slug"),
            ..draft("t", &content, &[])
        },
        "error.post_slug",
    )
    .await;
    let many: Vec<String> = (0..21).map(|i| format!("tag{i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    check(draft("t", &content, &many), "error.post_tags").await;
    let long_tag = "x".repeat(51);
    check(
        draft("t", &content, &[long_tag.as_str()]),
        "error.post_tags",
    )
    .await;
    check(draft("t", "{", &[]), "error.post_content").await;
    let deep = format!(
        "{}{}",
        r#"{"type":"doc","content":["#.to_string() + &"[".repeat(500),
        "]".repeat(500) + "]}"
    );
    check(draft("t", &deep, &[]), "error.post_content").await;
    // Over the document size limit: its own message.
    let big = doc_with(&"a".repeat(2 * 1024 * 1024 + 1024));
    check(draft("t", &big, &[]), "error.post_content_too_large").await;
    // Nothing above was stored.
    assert_eq!(posts::revisions(&e.db, &e.user, id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn tags_are_deduplicated_by_slug() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    let content = doc_with("x");
    posts::save(
        &e.db,
        &e.user,
        id,
        &draft("t", &content, &["Rust", "rust ", " SQLite", "!!!", ""]),
    )
    .await
    .unwrap();
    let tags = posts::get_for_edit(&e.db, &e.user, id).await.unwrap().tags;
    let names: Vec<_> = tags
        .iter()
        .map(|t| (t.slug.as_str(), t.name.as_str()))
        .collect();
    assert_eq!(names, [("rust", "Rust"), ("sqlite", "SQLite")]);
}

#[tokio::test]
async fn save_indexes_for_search() {
    let e = env().await;
    let id = saved(&e, "Đường về nhà", "Sao lưu dữ liệu").await;
    let (ids, _) = repo::posts::search(&e.db.read, r#""duong"*"#, false, false, None, 10, 0)
        .await
        .unwrap();
    assert_eq!(ids, [id]);
    let (ids, _) = repo::posts::search(&e.db.read, r#""du"*"#, false, false, None, 10, 0)
        .await
        .unwrap();
    assert_eq!(ids, [id]);
}

#[tokio::test]
async fn autosave_keeps_current_revision() {
    let e = env().await;
    let id = saved(&e, "T", "first").await;
    let before = post(&e, id).await.current_revision_id;
    let first = posts::autosave(&e.db, &e.user, id, "T2", &doc_with("draft text"))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let second = posts::autosave(&e.db, &e.user, id, "T3", &doc_with("more"))
        .await
        .unwrap();
    assert!(second > first, "overwritten autosave returns the new time");
    let p = post(&e, id).await;
    assert_eq!(p.current_revision_id, before);
    assert_eq!(p.title, "T");
    let ed = posts::get_for_edit(&e.db, &e.user, id).await.unwrap();
    let auto = ed.autosave.expect("autosave shown");
    assert_eq!(
        (auto.title.as_str(), auto.body_text.as_str()),
        ("T3", "more")
    );
    assert!(matches!(
        posts::autosave(&e.db, &e.user, id, "T", "{").await,
        Err(ServiceError::InvalidInput("error.post_content"))
    ));
    posts::save(&e.db, &e.user, id, &draft("T", &doc_with("final"), &[]))
        .await
        .unwrap();
    assert!(
        posts::get_for_edit(&e.db, &e.user, id)
            .await
            .unwrap()
            .autosave
            .is_none()
    );
}

#[tokio::test]
async fn restore_revision_creates_new_revision() {
    let e = env().await;
    let id = saved(&e, "A", "alpha").await;
    let first = post(&e, id).await.current_revision_id.unwrap();
    let content = doc_with("beta");
    let mut d = draft("B", &content, &["keep"]);
    d.summary = "sum";
    posts::save(&e.db, &e.user, id, &d).await.unwrap();
    posts::restore_revision(&e.db, &e.user, id, first)
        .await
        .unwrap();
    let ed = posts::get_for_edit(&e.db, &e.user, id).await.unwrap();
    assert_eq!(
        (ed.revision.title.as_str(), ed.revision.body_text.as_str()),
        ("A", "alpha")
    );
    assert_eq!(ed.post.title, "A");
    assert_eq!(ed.post.summary, "sum");
    assert_eq!(ed.tags.len(), 1);
    assert_ne!(ed.revision.id, first);
    assert_eq!(posts::revisions(&e.db, &e.user, id).await.unwrap().len(), 4);
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'post.revision_restored'",
    )
    .fetch_one(&e.db.read)
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn restore_foreign_revision_is_not_found() {
    let e = env().await;
    let a = saved(&e, "A", "x").await;
    let b = saved(&e, "B", "y").await;
    let rev_of_b = post(&e, b).await.current_revision_id.unwrap();
    assert!(matches!(
        posts::restore_revision(&e.db, &e.user, a, rev_of_b).await,
        Err(ServiceError::NotFound)
    ));
}

// ---- Life cycle (docs/uml/states.md §1) ----

use jiff::{SignedDuration, Timestamp};

/// A fixed "now" so no test depends on the wall clock.
fn fixed_now() -> Timestamp {
    "2026-06-01T00:00:00Z".parse().unwrap()
}

fn at(base: Timestamp, secs: i64) -> Timestamp {
    base.checked_add(SignedDuration::from_secs(secs)).unwrap()
}

async fn audit_count(e: &Env, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = ?")
        .bind(action)
        .fetch_one(&e.db.read)
        .await
        .unwrap()
}

fn conflict<T: std::fmt::Debug>(r: Result<T, ServiceError>) -> &'static str {
    match r {
        Err(ServiceError::Conflict(code)) => code,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

#[tokio::test]
async fn timestamps_match_sqlite_format() {
    let t: Timestamp = "2026-01-02T03:04:05.678912Z".parse().unwrap();
    assert_eq!(db::timestamp(t), "2026-01-02T03:04:05.678Z");
}

#[tokio::test]
async fn publish_sets_status_and_audits() {
    let e = env().await;
    let id = saved(&e, "Hello", "x").await;
    posts::publish(&e.db, &e.user, id).await.unwrap();
    let p = post(&e, id).await;
    assert_eq!(p.status, "published");
    assert!(p.published_at.is_some());
    assert_eq!(audit_count(&e, "post.published").await, 1);
    let target: String =
        sqlx::query_scalar("SELECT target FROM audit_log WHERE action = 'post.published'")
            .fetch_one(&e.db.read)
            .await
            .unwrap();
    assert_eq!(target, format!("post:{id}"));
}

#[tokio::test]
async fn publish_requires_title_and_gives_a_slug() {
    let e = env().await;
    let untitled = saved(&e, "", "x").await;
    match posts::publish(&e.db, &e.user, untitled).await {
        Err(ServiceError::InvalidInput(k)) => assert_eq!(k, "error.post_title_required"),
        other => panic!("{other:?}"),
    }
    let symbols = saved(&e, "!!!", "x").await;
    posts::publish(&e.db, &e.user, symbols).await.unwrap();
    assert_eq!(
        post(&e, symbols).await.slug,
        Some(format!("post-{symbols}"))
    );
}

#[tokio::test]
async fn transitions_follow_state_diagram() {
    let e = env().await;
    let now = fixed_now();
    let id = saved(&e, "T", "x").await;
    assert_eq!(
        conflict(posts::unpublish(&e.db, &e.user, id).await),
        "wrong_status"
    );
    assert_eq!(
        conflict(posts::unschedule(&e.db, &e.user, id).await),
        "wrong_status"
    );
    posts::schedule(&e.db, &e.user, id, at(now, 3600), now)
        .await
        .unwrap();
    posts::schedule(&e.db, &e.user, id, at(now, 7200), now)
        .await
        .unwrap();
    assert_eq!(audit_count(&e, "post.scheduled").await, 2);
    posts::unschedule(&e.db, &e.user, id).await.unwrap();
    let p = post(&e, id).await;
    assert_eq!((p.status.as_str(), p.published_at), ("draft", None));
    posts::schedule(&e.db, &e.user, id, at(now, 3600), now)
        .await
        .unwrap();
    posts::publish(&e.db, &e.user, id).await.unwrap();
    assert_eq!(
        conflict(posts::publish(&e.db, &e.user, id).await),
        "wrong_status"
    );
    assert_eq!(
        conflict(posts::unschedule(&e.db, &e.user, id).await),
        "wrong_status"
    );
    assert_eq!(
        conflict(posts::schedule(&e.db, &e.user, id, at(now, 60), now).await),
        "wrong_status"
    );
    let published_at = post(&e, id).await.published_at;
    posts::unpublish(&e.db, &e.user, id).await.unwrap();
    let p = post(&e, id).await;
    assert_eq!((p.status.as_str(), p.published_at), ("draft", published_at));
    for action in ["post.unscheduled", "post.unpublished"] {
        assert_eq!(audit_count(&e, action).await, 1, "{action}");
    }
}

#[tokio::test]
async fn schedule_rejects_past() {
    let e = env().await;
    let now = fixed_now();
    let id = saved(&e, "T", "x").await;
    for when in [now, at(now, -60)] {
        match posts::schedule(&e.db, &e.user, id, when, now).await {
            Err(ServiceError::InvalidInput(k)) => assert_eq!(k, "error.post_schedule_past"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(post(&e, id).await.status, "draft");
}

#[tokio::test]
async fn publish_due_publishes_only_due() {
    let e = env().await;
    let now = fixed_now();
    let soon = saved(&e, "Soon", "x").await;
    let later = saved(&e, "Later", "x").await;
    posts::schedule(&e.db, &e.user, soon, at(now, 1), now)
        .await
        .unwrap();
    posts::schedule(&e.db, &e.user, later, at(now, 3600), now)
        .await
        .unwrap();
    assert_eq!(posts::publish_due(&e.db, at(now, 2)).await.unwrap(), [soon]);
    let p = post(&e, soon).await;
    assert_eq!(p.status, "published");
    assert_eq!(p.published_at, Some(db::timestamp(at(now, 1))));
    assert_eq!(post(&e, later).await.status, "scheduled");
    assert!(
        posts::publish_due(&e.db, at(now, 2))
            .await
            .unwrap()
            .is_empty()
    );
    let by_scheduler: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'post.published' AND user_id IS NULL \
         AND json_extract(detail, '$.by') = 'scheduler'",
    )
    .fetch_one(&e.db.read)
    .await
    .unwrap();
    assert_eq!(by_scheduler, 1);
}

#[tokio::test]
async fn publish_due_skips_trashed() {
    let e = env().await;
    let now = fixed_now();
    let id = saved(&e, "T", "x").await;
    posts::schedule(&e.db, &e.user, id, at(now, 1), now)
        .await
        .unwrap();
    posts::trash(&e.db, &e.user, id).await.unwrap();
    assert!(
        posts::publish_due(&e.db, at(now, 86_400))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(post(&e, id).await.status, "scheduled");
}

#[tokio::test]
async fn restore_scheduled_becomes_draft() {
    let e = env().await;
    let now = fixed_now();
    let id = saved(&e, "T", "x").await;
    posts::schedule(&e.db, &e.user, id, at(now, 60), now)
        .await
        .unwrap();
    posts::trash(&e.db, &e.user, id).await.unwrap();
    posts::restore(&e.db, &e.user, id).await.unwrap();
    let p = post(&e, id).await;
    assert_eq!(
        (p.status.as_str(), p.published_at, p.deleted_at),
        ("draft", None, None)
    );
}

#[tokio::test]
async fn restore_published_stays_published() {
    let e = env().await;
    let id = saved(&e, "T", "x").await;
    posts::publish(&e.db, &e.user, id).await.unwrap();
    let published_at = post(&e, id).await.published_at;
    posts::trash(&e.db, &e.user, id).await.unwrap();
    posts::restore(&e.db, &e.user, id).await.unwrap();
    let p = post(&e, id).await;
    assert_eq!(
        (p.status.as_str(), p.published_at),
        ("published", published_at)
    );
    for action in ["post.trashed", "post.restored"] {
        assert_eq!(audit_count(&e, action).await, 1, "{action}");
    }
}

#[tokio::test]
async fn trashed_post_cannot_change() {
    let e = env().await;
    let now = fixed_now();
    let id = saved(&e, "T", "x").await;
    posts::trash(&e.db, &e.user, id).await.unwrap();
    let content = doc_with("y");
    assert_eq!(
        conflict(posts::publish(&e.db, &e.user, id).await),
        "in_trash"
    );
    assert_eq!(
        conflict(posts::save(&e.db, &e.user, id, &draft("T", &content, &[])).await),
        "in_trash"
    );
    assert_eq!(
        conflict(posts::autosave(&e.db, &e.user, id, "T", &content).await),
        "in_trash"
    );
    assert_eq!(conflict(posts::trash(&e.db, &e.user, id).await), "in_trash");
    assert_eq!(
        conflict(posts::schedule(&e.db, &e.user, id, at(now, 60), now).await),
        "in_trash"
    );
    assert_eq!(
        conflict(posts::unpublish(&e.db, &e.user, id).await),
        "in_trash"
    );
    assert_eq!(
        conflict(posts::restore(&e.db, &e.user, saved(&e, "U", "x").await).await),
        "not_in_trash"
    );
}

#[tokio::test]
async fn purge_requires_trash_and_removes_everything() {
    let e = env().await;
    let content = doc_with("purge me");
    let id = posts::create(&e.db, &e.user).await.unwrap();
    posts::save(&e.db, &e.user, id, &draft("Gone", &content, &["t"]))
        .await
        .unwrap();
    assert_eq!(
        conflict(
            posts::purge(
                &e.db,
                &e._dir.path().join("pages"),
                &e._dir.path().join("media"),
                &e.user,
                id
            )
            .await
        ),
        "not_in_trash"
    );
    posts::trash(&e.db, &e.user, id).await.unwrap();
    posts::purge(
        &e.db,
        &e._dir.path().join("pages"),
        &e._dir.path().join("media"),
        &e.user,
        id,
    )
    .await
    .unwrap();
    assert!(repo::posts::find(&e.db.read, id).await.unwrap().is_none());
    let revisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM post_revisions WHERE post_id = ?")
            .bind(id)
            .fetch_one(&e.db.read)
            .await
            .unwrap();
    assert_eq!(revisions, 0);
    assert!(
        repo::posts::search(&e.db.read, r#""purge"*"#, false, false, None, 10, 0)
            .await
            .unwrap()
            .0
            .is_empty()
    );
    let detail: String =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'post.purged'")
            .fetch_one(&e.db.read)
            .await
            .unwrap();
    assert!(
        detail.contains("Gone") && detail.contains("gone"),
        "{detail}"
    );
    assert!(matches!(
        posts::purge(
            &e.db,
            &e._dir.path().join("pages"),
            &e._dir.path().join("media"),
            &e.user,
            id
        )
        .await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn autosave_does_not_change_published_content() {
    let e = env().await;
    let id = saved(&e, "T", "published text").await;
    posts::publish(&e.db, &e.user, id).await.unwrap();
    let before = post(&e, id).await;
    posts::autosave(&e.db, &e.user, id, "T", &doc_with("work in progress"))
        .await
        .unwrap();
    let after = post(&e, id).await;
    assert_eq!(after.current_revision_id, before.current_revision_id);
    let current = repo::revisions::find(&e.db.read, after.current_revision_id.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.body_text, "published text");
    let (ids, _) = repo::posts::search(&e.db.read, r#""progress"*"#, true, false, None, 10, 0)
        .await
        .unwrap();
    assert!(ids.is_empty());
}

#[tokio::test]
async fn editing_published_post_keeps_published_at() {
    let e = env().await;
    let id = saved(&e, "T", "a").await;
    posts::publish(&e.db, &e.user, id).await.unwrap();
    let published_at = post(&e, id).await.published_at;
    posts::save(&e.db, &e.user, id, &draft("T2", &doc_with("b"), &[]))
        .await
        .unwrap();
    let p = post(&e, id).await;
    assert_eq!(
        (p.status.as_str(), p.published_at),
        ("published", published_at)
    );
}

// ---- Queries for the admin list and the public site ----

use featherpost::services::posts::AdminFilter;

async fn published_post(e: &Env, title: &str, text: &str, tags: &[&str]) -> i64 {
    let id = posts::create(&e.db, &e.user).await.unwrap();
    let content = doc_with(text);
    posts::save(&e.db, &e.user, id, &draft(title, &content, tags))
        .await
        .unwrap();
    posts::publish(&e.db, &e.user, id).await.unwrap();
    id
}

#[tokio::test]
async fn public_reads_hide_drafts_scheduled_and_trashed() {
    let e = env().await;
    let now = fixed_now();
    let draft_id = saved(&e, "Draft", "x").await;
    let scheduled = saved(&e, "Scheduled", "x").await;
    posts::schedule(&e.db, &e.user, scheduled, at(now, 3600), now)
        .await
        .unwrap();
    let live = published_post(&e, "Live", "x", &[]).await;
    let trashed = published_post(&e, "Trashed", "x", &[]).await;
    posts::trash(&e.db, &e.user, trashed).await.unwrap();

    let page = posts::list_published(&e.db, 1, 10).await.unwrap();
    assert_eq!(page.items.iter().map(|p| p.id).collect::<Vec<_>>(), [live]);
    assert_eq!(page.total, 1);
    for id in [draft_id, scheduled, trashed] {
        let slug = post(&e, id).await.slug.unwrap();
        assert!(
            posts::published_by_slug(&e.db, &slug)
                .await
                .unwrap()
                .is_none(),
            "{slug}"
        );
    }
    let shown = posts::published_by_slug(&e.db, "live")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((shown.id, shown.title.as_str()), (live, "Live"));
}

#[tokio::test]
async fn published_by_slug_serves_saved_content_not_autosave() {
    let e = env().await;
    let id = published_post(&e, "Live", "saved text", &["Rust"]).await;
    posts::autosave(&e.db, &e.user, id, "Live", &doc_with("unsaved"))
        .await
        .unwrap();
    let shown = posts::published_by_slug(&e.db, "live")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.body_html, "<p>saved text</p>");
    assert_eq!(
        shown
            .tags
            .iter()
            .map(|t| t.slug.as_str())
            .collect::<Vec<_>>(),
        ["rust"]
    );
    assert!(shown.fonts.is_empty());
}

#[tokio::test]
async fn list_published_orders_and_pages() {
    let e = env().await;
    let a = published_post(&e, "A", "x", &[]).await;
    let b = published_post(&e, "B", "x", &[]).await;
    let c = published_post(&e, "C", "x", &[]).await;
    let first = posts::list_published(&e.db, 1, 2).await.unwrap();
    assert_eq!(first.items.iter().map(|p| p.id).collect::<Vec<_>>(), [c, b]);
    assert_eq!(
        (first.total, first.pages(), first.page, first.per_page),
        (3, 2, 1, 2)
    );
    let second = posts::list_published(&e.db, 2, 2).await.unwrap();
    assert_eq!(second.items.iter().map(|p| p.id).collect::<Vec<_>>(), [a]);
    let zero = posts::list_published(&e.db, 0, 2).await.unwrap();
    assert_eq!(zero.page, 1);
    assert_eq!(zero.items.len(), 2);
    let clamped = posts::list_published(&e.db, 1, 1000).await.unwrap();
    assert_eq!(clamped.per_page, 50);
    let none = posts::list_published(&e.db, 1, 0).await.unwrap();
    assert_eq!(none.per_page, 1);
    let past_end = posts::list_published(&e.db, 9, 2).await.unwrap();
    assert!(past_end.items.is_empty());
    assert_eq!(past_end.total, 3);
}

#[tokio::test]
async fn by_tag() {
    let e = env().await;
    let tagged = published_post(&e, "Tagged", "x", &["Rust"]).await;
    published_post(&e, "Other", "x", &["Go"]).await;
    let hidden = saved(&e, "Hidden", "x").await;
    posts::save(
        &e.db,
        &e.user,
        hidden,
        &draft("Hidden", &doc_with("x"), &["Rust"]),
    )
    .await
    .unwrap();
    let (tag, page) = posts::list_published_by_tag(&e.db, "rust", 1, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tag.name, "Rust");
    assert_eq!(
        page.items.iter().map(|p| p.id).collect::<Vec<_>>(),
        [tagged]
    );
    assert_eq!(page.total, 1);
    assert!(
        posts::list_published_by_tag(&e.db, "nope", 1, 10)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn tags_of_unpublished_posts_stay_hidden() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    posts::save(
        &e.db,
        &e.user,
        id,
        &draft("Secret", &doc_with("x"), &["Acquisition of Foo"]),
    )
    .await
    .unwrap();
    assert!(
        posts::list_published_by_tag(&e.db, "acquisition-of-foo", 1, 10)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn published_or_scheduled_post_keeps_a_title() {
    let e = env().await;
    let now = fixed_now();
    let live = published_post(&e, "Live", "x", &[]).await;
    let scheduled = saved(&e, "Later", "x").await;
    posts::schedule(&e.db, &e.user, scheduled, at(now, 3600), now)
        .await
        .unwrap();
    for id in [live, scheduled] {
        match posts::save(&e.db, &e.user, id, &draft("   ", &doc_with("y"), &[])).await {
            Err(ServiceError::InvalidInput(k)) => assert_eq!(k, "error.post_title_required"),
            other => panic!("{other:?}"),
        }
    }
    // Restoring an untitled revision of a published post is refused too.
    let id = saved(&e, "", "x").await;
    let untitled = post(&e, id).await.current_revision_id.unwrap();
    posts::save(
        &e.db,
        &e.user,
        id,
        &draft("Now titled", &doc_with("x"), &[]),
    )
    .await
    .unwrap();
    posts::publish(&e.db, &e.user, id).await.unwrap();
    assert!(matches!(
        posts::restore_revision(&e.db, &e.user, id, untitled).await,
        Err(ServiceError::InvalidInput("error.post_title_required"))
    ));
    assert_eq!(
        posts::published_by_slug(&e.db, "now-titled")
            .await
            .unwrap()
            .unwrap()
            .title,
        "Now titled"
    );
}

#[tokio::test]
async fn purged_post_ids_are_not_reused() {
    let e = env().await;
    let id = saved(&e, "T", "x").await;
    posts::trash(&e.db, &e.user, id).await.unwrap();
    posts::purge(
        &e.db,
        &e._dir.path().join("pages"),
        &e._dir.path().join("media"),
        &e.user,
        id,
    )
    .await
    .unwrap();
    let next = posts::create(&e.db, &e.user).await.unwrap();
    assert!(next > id, "{next} reuses {id}");
}

#[tokio::test]
async fn search_ignores_accents_and_d() {
    let e = env().await;
    let id = published_post(&e, "Đường về nhà", "Sao lưu dữ liệu", &[]).await;
    saved(&e, "Đường nháp", "draft").await;
    for q in ["duong", "ve nha", "sao luu", "DỮ", "đường", "Duong Ve"] {
        let page = posts::search_published(&e.db, q, 1, 10).await.unwrap();
        assert_eq!(
            page.items.iter().map(|p| p.id).collect::<Vec<_>>(),
            [id],
            "{q}"
        );
    }
}

#[tokio::test]
async fn search_survives_fts_syntax() {
    let e = env().await;
    published_post(&e, "C++ and Rust", "x", &[]).await;
    for q in [
        "a\u{0}b",
        "\u{0}",
        "x\u{1}y\u{7f}",
        "c++",
        "\"unbalanced",
        "-foo",
        "NEAR(",
        "title:x",
        "*",
        "\"\"",
        "AND OR NOT",
        "",
        "   ",
        "a\"b\"c",
        "^",
        "(x",
    ] {
        let page = posts::search_published(&e.db, q, 1, 10).await;
        assert!(page.is_ok(), "{q:?}: {page:?}");
    }
    let hits = posts::search_published(&e.db, "c++", 1, 10).await.unwrap();
    assert_eq!(hits.total, 1);
    assert_eq!(
        posts::search_published(&e.db, "", 1, 10)
            .await
            .unwrap()
            .total,
        0
    );
}

#[tokio::test]
async fn admin_filters() {
    let e = env().await;
    let now = fixed_now();
    let draft_id = saved(&e, "Draft", "x").await;
    let scheduled = saved(&e, "Scheduled", "x").await;
    posts::schedule(&e.db, &e.user, scheduled, at(now, 3600), now)
        .await
        .unwrap();
    let live = published_post(&e, "Live", "x", &[]).await;
    let trashed = saved(&e, "Trashed", "x").await;
    posts::trash(&e.db, &e.user, trashed).await.unwrap();
    let ids = async |f: AdminFilter| {
        let mut ids: Vec<i64> =
            posts::list_admin(&e.db, &e.user, f, posts::AuthorFilter::Any, 1, 50)
                .await
                .unwrap()
                .items
                .iter()
                .map(|p| p.id)
                .collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(AdminFilter::All).await, [draft_id, scheduled, live]);
    assert_eq!(ids(AdminFilter::Drafts).await, [draft_id]);
    assert_eq!(ids(AdminFilter::Scheduled).await, [scheduled]);
    assert_eq!(ids(AdminFilter::Published).await, [live]);
    assert_eq!(ids(AdminFilter::Trash).await, [trashed]);
    let trash = posts::list_admin(
        &e.db,
        &e.user,
        AdminFilter::Trash,
        posts::AuthorFilter::Any,
        1,
        50,
    )
    .await
    .unwrap();
    assert!(trash.items[0].deleted_at.is_some());
}

#[tokio::test]
async fn republishing_keeps_the_original_date() {
    let e = env().await;
    let id = published_post(&e, "T", "x", &[]).await;
    let first = post(&e, id).await.published_at;
    posts::unpublish(&e.db, &e.user, id).await.unwrap();
    let p = post(&e, id).await;
    assert_eq!(
        (p.status.as_str(), p.published_at.clone()),
        ("draft", first.clone())
    );
    assert!(
        posts::published_by_slug(&e.db, "t")
            .await
            .unwrap()
            .is_none()
    );
    posts::publish(&e.db, &e.user, id).await.unwrap();
    assert_eq!(post(&e, id).await.published_at, first);
    // A draft that was never published gets the current time.
    let fresh = saved(&e, "Fresh", "x").await;
    posts::publish(&e.db, &e.user, fresh).await.unwrap();
    assert!(post(&e, fresh).await.published_at >= first);
}

#[tokio::test]
async fn preview_check_needs_a_live_post() {
    let e = env().await;
    let id = saved(&e, "T", "x").await;
    posts::check_previewable(&e.db, &e.user, id).await.unwrap();
    posts::trash(&e.db, &e.user, id).await.unwrap();
    assert!(matches!(
        posts::check_previewable(&e.db, &e.user, id).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        posts::check_previewable(&e.db, &e.user, 999_999).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn saved_revision_stores_outline_and_word_count() {
    let e = env().await;
    let heading = |t: &str| {
        serde_json::json!({"type": "heading", "attrs": {"level": 2},
            "content": [{"type": "text", "text": t}]})
    };
    let words = vec!["word"; 450].join(" ");
    let content = serde_json::json!({"type": "doc", "content": [
        heading("One"),
        {"type": "paragraph", "content": [{"type": "text", "text": words}]},
        heading("Two"),
    ]})
    .to_string();
    let id = posts::create(&e.db, &e.user).await.unwrap();
    posts::save(&e.db, &e.user, id, &draft("Long", &content, &[]))
        .await
        .unwrap();
    posts::publish(&e.db, &e.user, id).await.unwrap();
    let shown = posts::published_by_slug(&e.db, "long")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.outline.len(), 2);
    assert_eq!(shown.outline[0].id, "h-one");
    assert_eq!(shown.reading_minutes, 3);
    assert!(shown.body_html.contains(r#"<h2 id="h-one">"#));
}

/// Publish `id` with an exact `published_at`.
async fn published_at(e: &Env, id: i64, at: &str) {
    posts::publish(&e.db, &e.user, id).await.unwrap();
    repo::posts::set_status(&e.db.write, id, "published", Some(at))
        .await
        .unwrap();
}

fn slugs(
    links: (Option<posts::PostLink>, Option<posts::PostLink>),
) -> (Option<String>, Option<String>) {
    (links.0.map(|l| l.slug), links.1.map(|l| l.slug))
}

#[tokio::test]
async fn list_rows_carry_tag_slugs_and_reading_minutes() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    let words = vec!["word"; 450].join(" ");
    posts::save(
        &e.db,
        &e.user,
        id,
        &draft("Tagged", &doc_with(&words), &["Hà Nội", "Go"]),
    )
    .await
    .unwrap();
    posts::publish(&e.db, &e.user, id).await.unwrap();
    let short = saved(&e, "Short", "few words").await;
    posts::publish(&e.db, &e.user, short).await.unwrap();

    let page = posts::list_published(&e.db, 1, 10).await.unwrap();
    let row = page.items.iter().find(|r| r.id == id).unwrap();
    let tags: Vec<_> = row
        .tags
        .iter()
        .map(|t| (t.name.as_str(), t.slug.as_str()))
        .collect();
    assert_eq!(tags, [("Go", "go"), ("Hà Nội", "ha-noi")]);
    assert_eq!(row.reading_minutes, 3);
    let row = page.items.iter().find(|r| r.id == short).unwrap();
    assert_eq!(row.reading_minutes, 1);
}

#[tokio::test]
async fn neighbours_skip_drafts_and_trash() {
    let e = env().await;
    let a = saved(&e, "A", "a").await;
    let b = saved(&e, "B", "b").await;
    let c = saved(&e, "C", "c").await;
    let d = saved(&e, "D", "d").await;
    published_at(&e, a, "2026-01-01T00:00:00.000Z").await;
    published_at(&e, c, "2026-01-02T00:00:00.000Z").await;
    posts::trash(&e.db, &e.user, c).await.unwrap();
    published_at(&e, d, "2026-01-03T00:00:00.000Z").await;

    let (older, newer) = posts::neighbours(&e.db, d).await.unwrap();
    assert_eq!(older.as_ref().map(|l| l.title.as_str()), Some("A"));
    assert_eq!(slugs((older, newer)), (Some("a".into()), None));
    assert_eq!(
        slugs(posts::neighbours(&e.db, a).await.unwrap()),
        (None, Some("d".into()))
    );
    // A draft has no neighbours.
    assert_eq!(
        slugs(posts::neighbours(&e.db, b).await.unwrap()),
        (None, None)
    );
}

#[tokio::test]
async fn neighbours_break_ties_by_id() {
    let e = env().await;
    let a = saved(&e, "A", "a").await;
    let b = saved(&e, "B", "b").await;
    let c = saved(&e, "C", "c").await;
    for id in [a, b, c] {
        published_at(&e, id, "2026-01-01T00:00:00.000Z").await;
    }
    assert_eq!(
        slugs(posts::neighbours(&e.db, b).await.unwrap()),
        (Some("a".into()), Some("c".into()))
    );
    assert_eq!(
        slugs(posts::neighbours(&e.db, a).await.unwrap()),
        (None, Some("b".into()))
    );
}

#[tokio::test]
async fn sitemap_lists_only_published() {
    let e = env().await;
    let live = saved(&e, "Live", "x").await;
    let _draft = saved(&e, "Draft", "x").await;
    let gone = saved(&e, "Gone", "x").await;
    published_at(&e, live, "2026-01-01T00:00:00.000Z").await;
    published_at(&e, gone, "2026-01-02T00:00:00.000Z").await;
    posts::trash(&e.db, &e.user, gone).await.unwrap();

    let entries = posts::sitemap_entries(&e.db).await.unwrap();
    assert_eq!(
        entries.iter().map(|s| s.slug.as_str()).collect::<Vec<_>>(),
        ["live"]
    );
    assert_eq!(
        posts::last_change(&e.db).await.unwrap(),
        Some(entries[0].updated_at.clone())
    );
}

#[tokio::test]
async fn last_change_is_none_without_published_posts() {
    let e = env().await;
    saved(&e, "Draft", "x").await;
    assert_eq!(posts::last_change(&e.db).await.unwrap(), None);
}

#[tokio::test]
async fn latest_for_feed_is_newest_first_and_clamped() {
    let e = env().await;
    for (i, title) in ["One", "Two", "Three"].into_iter().enumerate() {
        let id = saved(&e, title, "x").await;
        published_at(&e, id, &format!("2026-01-0{}T00:00:00.000Z", i + 1)).await;
    }
    saved(&e, "Draft", "x").await;
    let titles = |v: Vec<posts::PublicPost>| v.into_iter().map(|p| p.title).collect::<Vec<_>>();
    assert_eq!(
        titles(posts::latest_for_feed(&e.db, 2).await.unwrap()),
        ["Three", "Two"]
    );
    assert_eq!(posts::latest_for_feed(&e.db, 0).await.unwrap().len(), 1);
    assert_eq!(posts::latest_for_feed(&e.db, 999).await.unwrap().len(), 3);
}

#[tokio::test]
async fn trashed_post_has_no_neighbours_and_is_nobodys_neighbour() {
    let e = env().await;
    let a = saved(&e, "A", "a").await;
    let b = saved(&e, "B", "b").await;
    let c = saved(&e, "C", "c").await;
    published_at(&e, a, "2026-01-01T00:00:00.000Z").await;
    published_at(&e, b, "2026-01-02T00:00:00.000Z").await;
    published_at(&e, c, "2026-01-03T00:00:00.000Z").await;
    posts::trash(&e.db, &e.user, b).await.unwrap();

    assert_eq!(
        slugs(posts::neighbours(&e.db, b).await.unwrap()),
        (None, None)
    );
    assert_eq!(
        slugs(posts::neighbours(&e.db, a).await.unwrap()),
        (None, Some("c".into()))
    );
    assert_eq!(
        slugs(posts::neighbours(&e.db, c).await.unwrap()),
        (Some("a".into()), None)
    );
}

#[tokio::test]
async fn last_change_ignores_posts_without_a_slug() {
    let e = env().await;
    let shown = saved(&e, "Shown", "x").await;
    let odd = saved(&e, "Odd", "x").await;
    published_at(&e, shown, "2026-01-01T00:00:00.000Z").await;
    published_at(&e, odd, "2026-01-02T00:00:00.000Z").await;
    sqlx::query(
        "UPDATE posts SET slug = NULL, updated_at = '2030-01-01T00:00:00.000Z' WHERE id = ?",
    )
    .bind(odd)
    .execute(&e.db.write)
    .await
    .unwrap();
    let shown_updated = post(&e, shown).await.updated_at;
    assert_eq!(
        posts::last_change(&e.db).await.unwrap(),
        Some(shown_updated)
    );
}

#[tokio::test]
async fn latest_for_feed_carries_tags_and_skips_trashed() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    posts::save(
        &e.db,
        &e.user,
        id,
        &draft("Tagged", &doc_with("body text"), &["Zeta", "alpha"]),
    )
    .await
    .unwrap();
    published_at(&e, id, "2026-01-01T00:00:00.000Z").await;
    let gone = saved(&e, "Gone", "x").await;
    published_at(&e, gone, "2026-01-02T00:00:00.000Z").await;
    posts::trash(&e.db, &e.user, gone).await.unwrap();

    let feed = posts::latest_for_feed(&e.db, 10).await.unwrap();
    assert_eq!(feed.len(), 1);
    assert_eq!(feed[0].slug, "tagged");
    assert!(feed[0].body_html.contains("body text"));
    assert_eq!(feed[0].body_text.trim(), "body text");
    assert_eq!(
        feed[0]
            .tags
            .iter()
            .map(|t| t.slug.as_str())
            .collect::<Vec<_>>(),
        ["alpha", "zeta"]
    );
}

#[tokio::test]
async fn feed_tags_are_sorted_by_name_ignoring_ascii_case() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    posts::save(
        &e.db,
        &e.user,
        id,
        &draft(
            "Many tags",
            &doc_with("x"),
            &["mango", "Banana", "apple", "Cherry"],
        ),
    )
    .await
    .unwrap();
    published_at(&e, id, "2026-01-01T00:00:00.000Z").await;
    let feed = posts::latest_for_feed(&e.db, 10).await.unwrap();
    let names: Vec<&str> = feed[0].tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["apple", "Banana", "Cherry", "mango"]);
}

#[tokio::test]
async fn corrupt_stored_outline_gives_an_empty_outline() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "heading", "attrs": {"level": 2},
         "content": [{"type": "text", "text": "Heading"}]}
    ]})
    .to_string();
    posts::save(&e.db, &e.user, id, &draft("Corrupt", &content, &[]))
        .await
        .unwrap();
    published_at(&e, id, "2026-01-01T00:00:00.000Z").await;
    assert_eq!(
        posts::published_by_slug(&e.db, "corrupt")
            .await
            .unwrap()
            .unwrap()
            .outline
            .len(),
        1
    );

    sqlx::query("UPDATE post_revisions SET outline_json = '{not json' WHERE post_id = ?")
        .bind(id)
        .execute(&e.db.write)
        .await
        .unwrap();
    let shown = posts::published_by_slug(&e.db, "corrupt")
        .await
        .unwrap()
        .unwrap();
    assert!(shown.outline.is_empty());
    assert!(shown.body_html.contains("Heading"));
    assert!(
        posts::latest_for_feed(&e.db, 5).await.unwrap()[0]
            .outline
            .is_empty()
    );
}

// ---- Media references (post_media) and purge ----

/// Store `bytes` as a media file and row the way the media service does
/// (file under `media/<aa>/<sha>.png`, one `media` row); returns its URL.
async fn stored_media(e: &Env, bytes: &[u8]) -> String {
    use sha2::Digest;
    let sha: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = format!("{}/{sha}.png", &sha[..2]);
    let file = e._dir.path().join("media").join(&path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, bytes).unwrap();
    sqlx::query(
        "INSERT INTO media (sha256, path, mime, size_bytes, width, height, original_name, uploaded_by) \
         VALUES (?, ?, 'image/png', ?, 1, 1, 'a.png', ?)",
    )
    .bind(&sha)
    .bind(&path)
    .bind(bytes.len() as i64)
    .bind(e.user.id)
    .execute(&e.db.write)
    .await
    .unwrap();
    format!("/media/{path}")
}

fn media_file(e: &Env, url: &str) -> std::path::PathBuf {
    e._dir
        .path()
        .join("media")
        .join(url.strip_prefix("/media/").unwrap())
}

/// A document with an image node for `src` and a link to `href`.
fn doc_with_media(src: Option<&str>, href: Option<&str>) -> String {
    let mut content = vec![];
    if let Some(src) = src {
        content.push(serde_json::json!({"type": "image", "attrs": {"src": src, "alt": ""}}));
    }
    if let Some(href) = href {
        content.push(serde_json::json!({"type": "paragraph", "content": [
            {"type": "text", "text": "file",
             "marks": [{"type": "link", "attrs": {"href": href}}]}
        ]}));
    }
    serde_json::json!({"type": "doc", "content": content}).to_string()
}

async fn refs(e: &Env, post_id: i64) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT m.path FROM post_media pm JOIN media m ON m.id = pm.media_id \
         WHERE pm.post_id = ? ORDER BY m.path",
    )
    .bind(post_id)
    .fetch_all(&e.db.read)
    .await
    .unwrap()
}

async fn media_rows(e: &Env) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM media")
        .fetch_one(&e.db.read)
        .await
        .unwrap()
}

fn path_of(url: &str) -> String {
    url.strip_prefix("/media/").unwrap().to_string()
}

#[tokio::test]
async fn saving_records_media_references_and_keeps_them() {
    let e = env().await;
    let a = stored_media(&e, b"image a").await;
    let b = stored_media(&e, b"image b").await;
    let unknown = format!("/media/ab/ab{}.png", "0".repeat(62));
    let id = posts::create(&e.db, &e.user).await.unwrap();
    posts::save(
        &e.db,
        &e.user,
        id,
        &draft("T", &doc_with_media(Some(&a), Some(&unknown)), &[]),
    )
    .await
    .unwrap();
    assert_eq!(refs(&e, id).await, [path_of(&a)]);
    // Removing the image keeps the reference: an older revision can come back.
    posts::save(
        &e.db,
        &e.user,
        id,
        &draft("T", &doc_with_media(None, Some(&b)), &[]),
    )
    .await
    .unwrap();
    let mut both = vec![path_of(&a), path_of(&b)];
    both.sort();
    assert_eq!(refs(&e, id).await, both);
}

#[tokio::test]
async fn create_autosave_and_restore_record_media_references() {
    let e = env().await;
    let a = stored_media(&e, b"image a").await;
    let b = stored_media(&e, b"image b").await;
    let id = posts::create_with(
        &e.db,
        &e.user,
        &draft("T", &doc_with_media(Some(&a), None), &[]),
    )
    .await
    .unwrap();
    assert_eq!(refs(&e, id).await, [path_of(&a)]);
    let first = post(&e, id).await.current_revision_id.unwrap();

    posts::autosave(&e.db, &e.user, id, "T", &doc_with_media(Some(&b), None))
        .await
        .unwrap();
    assert!(refs(&e, id).await.contains(&path_of(&b)));

    // Restoring a revision adds the references of its content (dropped
    // here by hand to see them come back).
    posts::save(&e.db, &e.user, id, &draft("T", &doc_with("plain"), &[]))
        .await
        .unwrap();
    sqlx::query("DELETE FROM post_media WHERE post_id = ?")
        .bind(id)
        .execute(&e.db.write)
        .await
        .unwrap();
    posts::restore_revision(&e.db, &e.user, id, first)
        .await
        .unwrap();
    assert_eq!(refs(&e, id).await, [path_of(&a)]);
}

#[tokio::test]
async fn purge_removes_only_media_no_other_post_uses() {
    let e = env().await;
    let only_a = stored_media(&e, b"only a").await;
    let shared = stored_media(&e, b"shared").await;
    let a = posts::create_with(
        &e.db,
        &e.user,
        &draft("A", &doc_with_media(Some(&only_a), Some(&shared)), &[]),
    )
    .await
    .unwrap();
    // B used `shared` in an older revision only.
    let b = posts::create_with(
        &e.db,
        &e.user,
        &draft("B", &doc_with_media(Some(&shared), None), &[]),
    )
    .await
    .unwrap();
    posts::save(&e.db, &e.user, b, &draft("B", &doc_with("no image"), &[]))
        .await
        .unwrap();

    posts::trash(&e.db, &e.user, a).await.unwrap();
    posts::purge(
        &e.db,
        &e._dir.path().join("pages"),
        &e._dir.path().join("media"),
        &e.user,
        a,
    )
    .await
    .unwrap();
    assert!(!media_file(&e, &only_a).exists());
    assert!(media_file(&e, &shared).exists());
    assert_eq!(media_rows(&e).await, 1);
    assert_eq!(refs(&e, b).await, [path_of(&shared)]);
    let detail: String =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'post.purged'")
            .fetch_one(&e.db.read)
            .await
            .unwrap();
    assert!(detail.contains(r#""media_removed":1"#), "{detail}");

    // Purging B too removes the last one.
    posts::trash(&e.db, &e.user, b).await.unwrap();
    posts::purge(
        &e.db,
        &e._dir.path().join("pages"),
        &e._dir.path().join("media"),
        &e.user,
        b,
    )
    .await
    .unwrap();
    assert!(!media_file(&e, &shared).exists());
    assert_eq!(media_rows(&e).await, 0);
}

#[tokio::test]
async fn purge_succeeds_when_a_media_file_is_already_gone() {
    let e = env().await;
    let url = stored_media(&e, b"gone").await;
    let id = posts::create_with(
        &e.db,
        &e.user,
        &draft("A", &doc_with_media(Some(&url), None), &[]),
    )
    .await
    .unwrap();
    std::fs::remove_file(media_file(&e, &url)).unwrap();
    posts::trash(&e.db, &e.user, id).await.unwrap();
    posts::purge(
        &e.db,
        &e._dir.path().join("pages"),
        &e._dir.path().join("media"),
        &e.user,
        id,
    )
    .await
    .unwrap();
    assert_eq!(media_rows(&e).await, 0);
}
