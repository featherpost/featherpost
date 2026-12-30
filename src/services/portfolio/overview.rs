//! What the admin's Portfolio screen shows: the page's content, its PDF and
//! its links.

use super::{Links, Pdf, PdfShown, PortfolioParts, pdf};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access};

/// The page's content: always an uploaded HTML page.
#[derive(Clone, Debug)]
pub struct Content {
    /// The post that is the page.
    pub post_id: i64,
    pub title: String,
    /// Published and not in the trash.
    pub published: bool,
    /// When the content last changed.
    pub changed_at: String,
    /// The uploaded file's name, while the current version is the one that
    /// upload made.
    pub source_name: Option<String>,
    /// The number of the current version, its size in bytes and how many
    /// files it holds.
    pub version: i64,
    pub size_bytes: i64,
    pub file_count: i64,
}

/// What the Portfolio screen shows.
#[derive(Clone, Debug)]
pub struct Overview {
    /// `None` while there is no page.
    pub content: Option<Content>,
    /// `None` while there is no PDF.
    pub pdf: Option<Pdf>,
    /// The page's own domain as saved.
    pub host: Option<String>,
    pub links: Links,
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

/// The page, its PDF and its links.
pub async fn overview(parts: &PortfolioParts<'_>, actor: &User) -> Result<Overview, ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let row = repo::portfolio::get(&parts.db.read).await?;
    let content = match repo::portfolio::find_post(&parts.db.read).await? {
        Some(post) => {
            let current = post
                .current_html_version_id
                .ok_or_else(|| anyhow::anyhow!("the portfolio has no current version"))?;
            let version = repo::html_posts::find_by_id(&parts.db.read, current)
                .await?
                .ok_or_else(|| anyhow::anyhow!("HTML version {current} missing"))?;
            Some(Content {
                post_id: post.id,
                published: post.status == "published" && post.deleted_at.is_none(),
                changed_at: row.content_changed_at.clone().unwrap_or(post.updated_at),
                title: post.title,
                source_name: row
                    .source_name
                    .clone()
                    .filter(|_| row.source_content_id == Some(current)),
                version: version.version,
                size_bytes: version.size_bytes,
                file_count: version.file_count,
            })
        }
        None => None,
    };
    let pdf = pdf::from_row(&parts.pages_dir, &row).await;
    Ok(Overview {
        host: row.host.clone(),
        content,
        pdf,
        links: Links {
            to_blog: row.link_to_blog,
            in_menu: row.in_blog_menu,
        },
        content_changed_at: row.content_changed_at,
    })
}
