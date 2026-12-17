//! What Blog › About shows: the page's content and its PDF.

use super::{AboutParts, Pdf, PdfShown, pdf};
use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access};

/// The page's content, as the admin section shows it.
#[derive(Clone, Debug)]
pub struct Content {
    /// The post that is the page.
    pub post_id: i64,
    /// `text` or `html`.
    pub kind: String,
    pub title: String,
    /// Published and not in the trash.
    pub published: bool,
    /// When the content last changed.
    pub changed_at: String,
    /// The uploaded file's name, while the current revision or version is
    /// the one that upload made.
    pub source_name: Option<String>,
    /// HTML only (`None` for text): the number of the current version.
    pub version: Option<i64>,
    /// HTML only: the version's size in bytes.
    pub size_bytes: Option<i64>,
    /// HTML only: how many files the version holds.
    pub file_count: Option<i64>,
}

/// What Blog › About shows.
#[derive(Clone, Debug)]
pub struct Overview {
    /// `None` while there is no page.
    pub content: Option<Content>,
    /// `None` while there is no PDF.
    pub pdf: Option<Pdf>,
    /// The content's stored change stamp, as the PDF forms send it back.
    pub content_changed_at: Option<String>,
}

impl Overview {
    /// What a PDF form of this state sends back.
    pub fn pdf_shown(&self) -> PdfShown {
        PdfShown {
            sha256: self
                .pdf
                .as_ref()
                .map(|pdf| pdf.sha256.clone())
                .unwrap_or_default(),
            content_changed_at: self.content_changed_at.clone().unwrap_or_default(),
        }
    }
}

/// Whether readers can open the page now.
pub async fn is_published(db: &Db) -> Result<bool, ServiceError> {
    Ok(repo::about::is_published(&db.read).await?)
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
    Ok(Overview {
        content,
        pdf,
        content_changed_at: row.content_changed_at,
    })
}
