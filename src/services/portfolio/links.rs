//! The two links between the portfolio and the blog, each on or off.

use serde_json::json;

use super::PortfolioParts;
use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access, detached};

/// Which way the page and the blog point at each other. Both on at first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Links {
    /// The page shows a link to the blog.
    pub to_blog: bool,
    /// The blog's menu and sitemap list the page.
    pub in_menu: bool,
}

/// Whether the blog's menu lists the page now: it is published and the
/// owner wants it there.
pub async fn in_menu(db: &Db) -> Result<bool, ServiceError> {
    Ok(repo::portfolio::in_menu(&db.read).await?)
}

/// Whether the page shows a link to the blog.
pub async fn link_to_blog(db: &Db) -> Result<bool, ServiceError> {
    Ok(repo::portfolio::get(&db.read).await?.link_to_blog)
}

/// Set both links, if the page is still the post `shown` (the one the
/// admin's tab showed). No page any more, or another one, is
/// `Conflict("portfolio_changed")`: nothing changes.
pub async fn set_links(
    parts: &PortfolioParts<'_>,
    actor: &User,
    shown: i64,
    links: Links,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (owned, actor) = (parts.owned(), actor.clone());
    detached(async move {
        let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
        let page = repo::portfolio::find_post(&mut *tx).await?;
        if page.is_none_or(|page| page.id != shown) {
            return Err(ServiceError::Conflict("portfolio_changed"));
        }
        let row = repo::portfolio::get(&mut *tx).await?;
        if (row.link_to_blog, row.in_blog_menu) == (links.to_blog, links.in_menu) {
            return Ok(());
        }
        repo::portfolio::set_links(&mut *tx, links.to_blog, links.in_menu).await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "portfolio.links_changed",
            Some("portfolio_page"),
            &json!({ "to_blog": links.to_blog, "in_menu": links.in_menu }),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        owned.pages.clear_pages();
        Ok(())
    })
    .await
}
