//! The portfolio: the HTML post that holds it (made by an import), its
//! optional PDF and its two links to and from the blog. What takes an
//! `actor` is for users who manage the blog; any other user meets
//! `NotFound`. The rest is what readers and signed previews get.

mod delete;
mod host;
mod links;
mod overview;
mod pdf;

use std::path::PathBuf;
use std::sync::Arc;

use crate::db::Db;
use crate::repo;
use crate::services::{ClearPages, ServiceError};

pub use delete::delete_page;
pub use host::{own_host, published_id, set_host};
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

/// Whether readers can open the page now.
pub async fn is_published(db: &Db) -> Result<bool, ServiceError> {
    Ok(repo::portfolio::is_published(&db.read).await?)
}
