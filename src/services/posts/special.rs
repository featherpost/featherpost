//! Content uploaded for a special page: what the page takes from the file, a
//! new revision for an About page written as text, and the swap when the
//! upload is of the other kind. A row never changes its kind, so a new post
//! then takes the page's place. (The portfolio is always HTML.)

use serde_json::json;
use sqlx::SqliteConnection;

use crate::db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::users::User;

use super::checks::{audit, editable_text_post};
use super::edit::Draft;
use super::fields::save_in;
use super::{Post, Special};

/// What an uploaded file says about the page.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stated<'a> {
    /// A title the file states for the page; replaces the page's title.
    pub title: Option<&'a str>,
    /// A summary the file states; replaces the page's summary.
    pub summary: Option<&'a str>,
    /// The title of a page that has none yet.
    pub fallback_title: &'a str,
}

/// The title the page has after the upload: the stated one, else the one
/// it has, else the fallback.
pub(crate) fn title_after<'a>(current: Option<&'a Post>, stated: &Stated<'a>) -> &'a str {
    stated
        .title
        .or(current.map(|page| page.title.as_str()))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(stated.fallback_title)
}

/// The summary the page has after the upload: the stated one, else the
/// one it has.
fn summary_after<'a>(current: Option<&'a Post>, stated: &Stated<'a>) -> &'a str {
    stated
        .summary
        .or(current.map(|page| page.summary.as_str()))
        .unwrap_or("")
}

/// Make `content_json` the About page's content, inside `tx` (not
/// committed): a new revision of a text page, else a new post in the
/// page's place. `source_name` is the uploaded file's name. The audit row
/// of the content is the caller's. Returns the page's post ID.
pub(crate) async fn put_text(
    tx: &mut SqliteConnection,
    actor: &User,
    content_json: &str,
    stated: &Stated<'_>,
    source_name: &str,
) -> Result<i64, ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    // The one write connection serialises uploads, so the page read here is
    // the page until the commit.
    let id = match repo::about::find_post(&mut *tx).await? {
        Some(page) if page.kind != "html" => page.id,
        _ => {
            let id = repo::posts::insert(&mut *tx, actor.id).await?;
            take_over(tx, actor, Special::About, id, stated).await?;
            id
        }
    };
    let page = editable_text_post(tx, actor, id).await?;
    let draft = Draft {
        title: title_after(Some(&page), stated),
        summary: summary_after(Some(&page), stated),
        slug: None,
        content_json,
        tags: &[],
        cover_media_id: None,
    };
    let revision = save_in(tx, actor, &page, &draft, None, Some(source_name)).await?;
    repo::about::set_source(&mut *tx, Some(source_name), Some(revision)).await?;
    Ok(id)
}

/// The post that is `page` now, if there is one.
pub(crate) async fn find_page(
    tx: &mut SqliteConnection,
    page: Special,
) -> Result<Option<Post>, ServiceError> {
    Ok(match page {
        Special::About => repo::about::find_post(&mut *tx).await?,
        Special::Portfolio => repo::portfolio::find_post(&mut *tx).await?,
    })
}

/// Make the new, empty post `new_id` the special page `page`, inside `tx`
/// (not committed). A page already there gives it its title, summary, status
/// and date, and goes to the trash as a draft (`about_old`,
/// `portfolio_old`); without one the new page is a draft. Audited as
/// `….replaced` or `….created`.
pub(crate) async fn take_over(
    tx: &mut SqliteConnection,
    actor: &User,
    page: Special,
    new_id: i64,
    stated: &Stated<'_>,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (placement, former, created, replaced) = match page {
        Special::About => ("about", "about_old", "about.created", "about.replaced"),
        Special::Portfolio => (
            "portfolio",
            "portfolio_old",
            "portfolio.created",
            "portfolio.replaced",
        ),
    };
    let old = find_page(tx, page).await?;
    if let Some(old) = &old {
        // The page is never scheduled: anything but published is a draft.
        let (status, published_at) = match old.status.as_str() {
            "scheduled" => ("draft", None),
            status => (status, old.published_at.as_deref()),
        };
        repo::posts::set_status(&mut *tx, new_id, status, published_at).await?;
        // The old page leaves first: only one row may be the page.
        repo::posts::set_placement(&mut *tx, old.id, former).await?;
        repo::posts::set_status(&mut *tx, old.id, "draft", published_at).await?;
        let now = db::timestamp(jiff::Timestamp::now());
        repo::posts::set_deleted(&mut *tx, old.id, Some(&now)).await?;
    }
    repo::posts::set_placement(&mut *tx, new_id, placement).await?;
    let title = title_after(old.as_ref(), stated);
    let summary = summary_after(old.as_ref(), stated);
    repo::posts::set_meta(&mut *tx, new_id, title, summary, None).await?;
    let (action, detail) = match &old {
        Some(old) => (
            replaced,
            json!({ "old_post_id": old.id, "new_post_id": new_id }),
        ),
        None => (created, json!({ "how": "upload" })),
    };
    audit(tx, Some(actor.id), action, new_id, detail).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::posts::tests::author;

    #[tokio::test]
    async fn the_title_is_stated_then_kept_then_the_fallback() {
        let (_dir, db) = test_db().await;
        let id = repo::posts::insert(&db.write, author(&db).await)
            .await
            .unwrap();
        let mut page = repo::posts::find(&db.read, id).await.unwrap().unwrap();
        let silent = Stated {
            title: None,
            summary: None,
            fallback_title: "file",
        };
        let stated = Stated {
            title: Some("Stated"),
            summary: Some("New"),
            ..silent
        };
        assert_eq!(title_after(None, &silent), "file");
        assert_eq!(title_after(Some(&page), &silent), "file");
        page.title = "Kept".to_string();
        page.summary = "Old".to_string();
        assert_eq!(title_after(Some(&page), &silent), "Kept");
        assert_eq!(title_after(Some(&page), &stated), "Stated");
        assert_eq!(summary_after(Some(&page), &silent), "Old");
        assert_eq!(summary_after(Some(&page), &stated), "New");
        assert_eq!(summary_after(None, &silent), "");
    }
}
