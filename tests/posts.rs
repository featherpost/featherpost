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
    assert_eq!(posts::revisions(&e.db, id).await.unwrap().len(), 1);
    let ed = posts::get_for_edit(&e.db, id).await.unwrap();
    assert_eq!(Some(ed.revision.id), ed.post.current_revision_id);
    assert!(ed.autosave.is_none());
    assert!(matches!(
        posts::get_for_edit(&e.db, id + 1).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn save_sets_slug_from_title_and_renders() {
    let e = env().await;
    let id = saved(&e, "Đường về nhà", "Xin chào").await;
    let ed = posts::get_for_edit(&e.db, id).await.unwrap();
    assert_eq!(ed.post.slug.as_deref(), Some("duong-ve-nha"));
    assert_eq!(ed.post.title, "Đường về nhà");
    assert_eq!(ed.revision.body_html, "<p>Xin chào</p>");
    assert_eq!(ed.revision.body_text, "Xin chào");
    assert_eq!(posts::revisions(&e.db, id).await.unwrap().len(), 2);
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
    // Nothing above was stored.
    assert_eq!(posts::revisions(&e.db, id).await.unwrap().len(), 1);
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
    let tags = posts::get_for_edit(&e.db, id).await.unwrap().tags;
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
    let (ids, _) = repo::posts::search(&e.db.read, r#""duong"*"#, false, 10, 0)
        .await
        .unwrap();
    assert_eq!(ids, [id]);
    let (ids, _) = repo::posts::search(&e.db.read, r#""du"*"#, false, 10, 0)
        .await
        .unwrap();
    assert_eq!(ids, [id]);
}

#[tokio::test]
async fn autosave_keeps_current_revision() {
    let e = env().await;
    let id = saved(&e, "T", "first").await;
    let before = post(&e, id).await.current_revision_id;
    posts::autosave(&e.db, &e.user, id, "T2", &doc_with("draft text"))
        .await
        .unwrap();
    posts::autosave(&e.db, &e.user, id, "T3", &doc_with("more"))
        .await
        .unwrap();
    let p = post(&e, id).await;
    assert_eq!(p.current_revision_id, before);
    assert_eq!(p.title, "T");
    let ed = posts::get_for_edit(&e.db, id).await.unwrap();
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
        posts::get_for_edit(&e.db, id)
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
    let ed = posts::get_for_edit(&e.db, id).await.unwrap();
    assert_eq!(
        (ed.revision.title.as_str(), ed.revision.body_text.as_str()),
        ("A", "alpha")
    );
    assert_eq!(ed.post.title, "A");
    assert_eq!(ed.post.summary, "sum");
    assert_eq!(ed.tags.len(), 1);
    assert_ne!(ed.revision.id, first);
    assert_eq!(posts::revisions(&e.db, id).await.unwrap().len(), 4);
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

fn conflict(r: Result<(), ServiceError>) -> &'static str {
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
    let now = Timestamp::now();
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
    posts::unpublish(&e.db, &e.user, id).await.unwrap();
    let p = post(&e, id).await;
    assert_eq!((p.status.as_str(), p.published_at), ("draft", None));
    for action in ["post.unscheduled", "post.unpublished"] {
        assert_eq!(audit_count(&e, action).await, 1, "{action}");
    }
}

#[tokio::test]
async fn schedule_rejects_past() {
    let e = env().await;
    let now = Timestamp::now();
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
    let now = Timestamp::now();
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
    let now = Timestamp::now();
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
    let now = Timestamp::now();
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
    let now = Timestamp::now();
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
        conflict(posts::purge(&e.db, &e.user, id).await),
        "not_in_trash"
    );
    posts::trash(&e.db, &e.user, id).await.unwrap();
    posts::purge(&e.db, &e.user, id).await.unwrap();
    assert!(repo::posts::find(&e.db.read, id).await.unwrap().is_none());
    let revisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM post_revisions WHERE post_id = ?")
            .bind(id)
            .fetch_one(&e.db.read)
            .await
            .unwrap();
    assert_eq!(revisions, 0);
    assert!(
        repo::posts::search(&e.db.read, r#""purge"*"#, false, 10, 0)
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
        posts::purge(&e.db, &e.user, id).await,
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
    let (ids, _) = repo::posts::search(&e.db.read, r#""progress"*"#, true, 10, 0)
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
