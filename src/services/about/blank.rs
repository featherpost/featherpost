//! Starting the About page from the editor, with an empty draft.

use serde_json::json;

use super::{AboutParts, pdf};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access, posts};

/// Start the page with an empty text draft and return its ID; when the
/// page exists already, its ID (two calls at once make one page).
pub async fn start_blank(parts: &AboutParts<'_>, actor: &User) -> Result<i64, ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (owned, actor) = (parts.owned(), actor.clone());
    pdf::detached(async move {
        // The one write connection serialises this, so the check below
        // holds until the commit.
        let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
        if let Some(post) = repo::about::find_post(&mut *tx).await? {
            return Ok(post.id);
        }
        let id = posts::create_in(&mut tx, &actor).await?;
        repo::about::set_placement(&mut *tx, id, "about").await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "about.created",
            Some(&format!("post:{id}")),
            &json!({ "how": "blank" }),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        owned.pages.clear_pages();
        Ok(id)
    })
    .await
}
