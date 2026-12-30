//! The portfolio: the HTML post that holds it (made by an import), its
//! optional PDF and its two links to and from the blog. What takes an
//! `actor` is for users who manage the blog; any other user meets
//! `NotFound`. The rest is what readers and signed previews get.

mod delete;
mod links;
mod overview;
mod pdf;

use std::path::PathBuf;
use std::sync::Arc;

use crate::config::Config;
use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ClearPages, ServiceError, access, posts};

pub use delete::delete_page;
pub use links::{Links, in_menu, link_to_blog, set_links};
pub use overview::{Content, Overview, overview};
pub use pdf::{
    LABEL_MAX, PDF_MAX, Pdf, PdfShown, confirm_pdf, default_label, pdf_path, published_pdf,
    remove_pdf, set_pdf, set_pdf_label, stored_pdf,
};

/// The parts of the application state the portfolio services work on (see
/// `AppState::portfolio_parts`).
pub struct PortfolioParts<'a> {
    /// The database handle (read pool and the one write connection).
    pub db: &'a Db,
    /// `DATA_DIR/pages`.
    pub pages_dir: PathBuf,
    /// Owned, so a change can finish on its own task (see
    /// [`detached`](crate::services::detached)).
    pub pages: Arc<dyn ClearPages>,
}

/// What a change that outlives its caller owns.
struct Owned {
    db: Db,
    pages_dir: PathBuf,
    pages: Arc<dyn ClearPages>,
}

impl PortfolioParts<'_> {
    fn owned(&self) -> Owned {
        Owned {
            db: self.db.clone(),
            pages_dir: self.pages_dir.clone(),
            pages: self.pages.clone(),
        }
    }
}

/// Publish the page, the post `id`. Readers can open it only on its own
/// domain, so without `PORTFOLIO_HOST` it is refused.
pub async fn publish(cfg: &Config, db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    if cfg.portfolio_host.is_none() {
        return Err(ServiceError::InvalidInput("error.portfolio_no_host"));
    }
    posts::publish_portfolio(db, actor, id).await
}

/// The post that is the published page, if any.
pub async fn published_id(db: &Db) -> Result<Option<i64>, ServiceError> {
    if !repo::portfolio::is_published(&db.read).await? {
        return Ok(None);
    }
    Ok(repo::portfolio::find_post(&db.read).await?.map(|p| p.id))
}
