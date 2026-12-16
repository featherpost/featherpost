//! The About page: the post that holds it (made by an import or written
//! in the editor) and its optional PDF. Everything here is for users who
//! manage the blog; any other user meets `NotFound`.

mod pdf;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ClearPages, ServiceError, access, posts};

pub use pdf::{PDF_MAX, Pdf, confirm_pdf, pdf_path, published_pdf, remove_pdf, set_pdf};

/// The parts of the application state the About page services work on
/// (see `AppState::about_parts`).
pub struct AboutParts<'a> {
    pub db: &'a Db,
    /// `DATA_DIR/pages`.
    pub pages_dir: PathBuf,
    /// Owned, so a change can finish on its own task (see [`pdf::detached`]).
    pub pages: Arc<dyn ClearPages>,
}

/// What a change that outlives its caller owns.
pub(crate) struct Owned {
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

/// The page's content, as the admin section shows it.
#[derive(Clone, Debug)]
pub struct Content {
    pub post_id: i64,
    /// `text` or `html`.
    pub kind: String,
    pub title: String,
    pub published: bool,
    /// When the content last changed.
    pub changed_at: String,
    /// The uploaded file's name, while the current revision or version is
    /// the one that upload made.
    pub source_name: Option<String>,
    /// HTML only: the number of the current version, its size and files.
    pub version: Option<i64>,
    pub size_bytes: Option<i64>,
    pub file_count: Option<i64>,
}

/// What Blog › About shows.
#[derive(Clone, Debug)]
pub struct Overview {
    pub content: Option<Content>,
    pub pdf: Option<Pdf>,
}

/// The page and its PDF.
pub async fn overview(parts: &AboutParts<'_>, actor: &User) -> Result<Overview, ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let row = repo::about::get(&parts.db.read).await?;
    let content = match repo::about::find_post(&parts.db.read).await? {
        Some(post) => {
            let current = if post.kind == "html" {
                post.current_html_version_id
            } else {
                post.current_revision_id
            };
            let version = match (post.kind.as_str(), post.current_html_version_id) {
                ("html", Some(id)) => repo::html_posts::find_by_id(&parts.db.read, id).await?,
                _ => None,
            };
            let source_name = row
                .source_name
                .clone()
                .filter(|_| current.is_some() && row.source_content_id == current);
            Some(Content {
                post_id: post.id,
                kind: post.kind.clone(),
                title: post.title.clone(),
                published: post.status == "published" && post.deleted_at.is_none(),
                changed_at: row
                    .content_changed_at
                    .clone()
                    .unwrap_or_else(|| post.updated_at.clone()),
                source_name,
                version: version.as_ref().map(|v| v.version),
                size_bytes: version.as_ref().map(|v| v.size_bytes),
                file_count: version.as_ref().map(|v| v.file_count),
            })
        }
        None => None,
    };
    let pdf = pdf::from_row(&parts.pages_dir, &row).await;
    Ok(Overview { content, pdf })
}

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
