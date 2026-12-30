//! Deleting the portfolio: the post goes to the trash as a draft
//! (`portfolio_old`, so only an admin sees it and restoring makes it an
//! ordinary post), the PDF goes for good with its button's text, and the
//! links are on again for the next page.

use serde_json::json;

use super::{PortfolioParts, pdf};
use crate::db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access, detached};

/// Delete the page, if it is still the post `shown` (the one the admin's
/// tab showed) with the PDF `shown_pdf` (its hash; empty for none). No page
/// any more is not an error. Another post in its place, or another PDF, is `Conflict("portfolio_changed")`: nothing changes.
pub async fn delete_page(
    parts: &PortfolioParts<'_>,
    actor: &User,
    shown: i64,
    shown_pdf: &str,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (owned, actor) = (parts.owned(), actor.clone());
    let shown_pdf = shown_pdf.to_string();
    detached(async move {
        // No PDF changes meanwhile: its removal is for good.
        let _change = pdf::CHANGE.lock().await;
        let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
        let Some(page) = repo::portfolio::find_post(&mut *tx).await? else {
            return Ok(());
        };
        if page.id != shown {
            return Err(ServiceError::Conflict("portfolio_changed"));
        }
        let pdf = repo::portfolio::get(&mut *tx).await?.pdf_sha256;
        if pdf.as_deref().unwrap_or_default() != shown_pdf {
            return Err(ServiceError::Conflict("portfolio_changed"));
        }
        repo::posts::set_placement(&mut *tx, page.id, "portfolio_old").await?;
        repo::posts::set_status(&mut *tx, page.id, "draft", page.published_at.as_deref()).await?;
        let now = db::timestamp(jiff::Timestamp::now());
        repo::posts::set_deleted(&mut *tx, page.id, Some(&now)).await?;
        repo::portfolio::clear_pdf(&mut *tx).await?;
        repo::portfolio::set_source(&mut *tx, None, None).await?;
        repo::portfolio::set_pdf_label(&mut *tx, None).await?;
        repo::portfolio::set_links(&mut *tx, true, true).await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "portfolio.deleted",
            Some(&format!("post:{}", page.id)),
            &json!({ "pdf_removed": pdf.is_some() }),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        owned.pages.clear_pages();
        if let Some(pdf) = pdf {
            pdf::remove_unnamed(&owned, &pdf).await;
        }
        Ok(())
    })
    .await
}
