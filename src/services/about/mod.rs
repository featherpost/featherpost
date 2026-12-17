//! The About page: the post that holds it (made by an import or written
//! in the editor) and its optional PDF. What takes an `actor` is for users
//! who manage the blog; any other user meets `NotFound`. The rest is what
//! readers and signed previews get.

mod blank;
mod delete;
mod overview;
mod pdf;

use std::path::PathBuf;
use std::sync::Arc;

use crate::db::Db;
use crate::services::ClearPages;

pub use blank::start_blank;
pub use delete::delete_page;
pub use overview::{Content, Overview, is_published, overview};
pub use pdf::{
    LABEL_MAX, PDF_MAX, Pdf, PdfShown, confirm_pdf, pdf_path, published_pdf, remove_pdf, set_pdf,
    set_pdf_label, stored_pdf,
};

/// The parts of the application state the About page services work on
/// (see `AppState::about_parts`).
pub struct AboutParts<'a> {
    /// The database handle (read pool and the one write connection).
    pub db: &'a Db,
    /// `DATA_DIR/pages`.
    pub pages_dir: PathBuf,
    /// Owned, so a change can finish on its own task (see [`pdf::detached`]).
    pub pages: Arc<dyn ClearPages>,
}

/// What a change that outlives its caller owns.
struct Owned {
    db: Db,
    pages_dir: PathBuf,
    pages: Arc<dyn ClearPages>,
}

impl AboutParts<'_> {
    fn owned(&self) -> Owned {
        Owned {
            db: self.db.clone(),
            pages_dir: self.pages_dir.clone(),
            pages: self.pages.clone(),
        }
    }
}
