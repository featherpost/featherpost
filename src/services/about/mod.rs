//! The About page: the post that holds it (made by an import or written
//! in the editor). What takes an `actor` is for users who manage the blog; any
//! other user meets `NotFound`.

mod blank;
mod delete;
mod overview;

use std::sync::Arc;

use crate::db::Db;
use crate::services::ClearPages;

pub use blank::start_blank;
pub use delete::delete_page;
pub use overview::{Content, Overview, is_published, overview};

/// The parts of the application state the About page services work on
/// (see `AppState::about_parts`).
pub struct AboutParts<'a> {
    /// The database handle (read pool and the one write connection).
    pub db: &'a Db,
    /// Owned, so a change can finish on its own task (see
    /// [`detached`](crate::services::detached)).
    pub pages: Arc<dyn ClearPages>,
}

/// What a change that outlives its caller owns.
struct Owned {
    db: Db,
    pages: Arc<dyn ClearPages>,
}

impl AboutParts<'_> {
    fn owned(&self) -> Owned {
        Owned {
            db: self.db.clone(),
            pages: self.pages.clone(),
        }
    }
}
