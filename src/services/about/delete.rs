//! Deleting the About page: the post goes to the trash as a draft
//! (`about_old`, so only an admin sees it and restoring makes it an
//! ordinary post).

use serde_json::json;

use super::AboutParts;
use crate::db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access, detached};

/// Delete the page, if it is still the post `shown` (the one the admin's
/// tab showed). No page any more is not an error. Another post in its
/// place is `Conflict("about_changed")`: nothing changes.
pub async fn delete_page(
    parts: &AboutParts<'_>,
    actor: &User,
    shown: i64,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (owned, actor) = (parts.owned(), actor.clone());
    detached(async move {
        let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
        let Some(page) = repo::about::find_post(&mut *tx).await? else {
            return Ok(());
        };
        if page.id != shown {
            return Err(ServiceError::Conflict("about_changed"));
        }
        repo::posts::set_placement(&mut *tx, page.id, "about_old").await?;
        // As when a page of the other kind replaces it: a draft in the trash.
        repo::posts::set_status(&mut *tx, page.id, "draft", page.published_at.as_deref()).await?;
        let now = db::timestamp(jiff::Timestamp::now());
        repo::posts::set_deleted(&mut *tx, page.id, Some(&now)).await?;
        repo::about::set_source(&mut *tx, None, None).await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "about.deleted",
            Some(&format!("post:{}", page.id)),
            &json!({}),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        owned.pages.clear_pages();
        Ok(())
    })
    .await
}
