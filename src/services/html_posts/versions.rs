//! The stored versions of an HTML post: listed, rolled back, shown to
//! readers, their display mode, and their files removed.

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::json;

use crate::db::Db;
use crate::repo;
use crate::repo::html_posts::VersionRow;
use crate::services::posts::{self, Post, Special};
use crate::services::users::User;
use crate::services::{ServiceError, staging};

use super::edit::{editable, editable_html_post};
use super::text::page_text;
use super::upload::index;
use super::{HtmlParts, internal, post_dir, version_dir};

/// How an HTML post is shown on the public site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayMode {
    /// In a frame inside the theme's post page.
    Embedded,
    /// A bare page with the frame filling the window.
    Fullscreen,
}

impl DisplayMode {
    /// The stored value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Embedded => "embedded",
            Self::Fullscreen => "fullscreen",
        }
    }

    /// Parse a stored or submitted value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "embedded" => Some(Self::Embedded),
            "fullscreen" => Some(Self::Fullscreen),
            _ => None,
        }
    }
}

/// One stored version of an HTML post.
#[derive(Clone, Debug, serde::Serialize)]
pub struct HtmlVersion {
    pub id: i64,
    pub post_id: i64,
    pub version: i64,
    /// Path of the entry page inside the version folder.
    pub entry: String,
    pub file_count: i64,
    pub size_bytes: i64,
    /// SHA-256 of the upload, lowercase hex.
    pub sha256: String,
    /// Paths of the upload that were not stored.
    pub skipped: Vec<String>,
    /// Words of the entry page's visible text.
    pub word_count: i64,
    /// The start of that text, at most [`EXCERPT_CHARS`] characters.
    pub excerpt: String,
    pub created_at: String,
    pub created_by: Option<i64>,
    /// Whether it is the post's live version.
    pub current: bool,
}

impl HtmlVersion {
    pub(super) fn from_row(row: VersionRow, current_id: Option<i64>) -> Self {
        let skipped = serde_json::from_str(&row.skipped).unwrap_or_else(|error| {
            tracing::warn!(version_id = row.id, %error, "stored skipped list is not valid JSON");
            Vec::new()
        });
        Self {
            current: current_id == Some(row.id),
            id: row.id,
            post_id: row.post_id,
            version: row.version,
            entry: row.entry_file,
            file_count: row.file_count,
            size_bytes: row.size_bytes,
            sha256: row.sha256,
            skipped,
            word_count: row.word_count,
            excerpt: row.excerpt,
            created_at: row.created_at,
            created_by: row.created_by,
        }
    }
}

/// A version readers may open (see [`public_version`]).
#[derive(Clone, Debug)]
pub struct PublicVersion {
    pub version: HtmlVersion,
    /// The special page its post is, if any.
    pub special: Option<Special>,
}

/// What the public site needs to show an HTML post: which file of which
/// version to frame, and how.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct HtmlView {
    pub post_id: i64,
    pub version: i64,
    /// Path of the entry page inside the version folder.
    pub entry: String,
    pub mode: DisplayMode,
}

impl HtmlView {
    /// The view of `post` at its current version, read from the version
    /// row `row`. An unknown stored mode shows the post embedded.
    pub(crate) fn new(post: &Post, row: &VersionRow) -> Self {
        Self {
            post_id: post.id,
            version: row.version,
            entry: row.entry_file.clone(),
            mode: DisplayMode::parse(&post.display_mode).unwrap_or(DisplayMode::Embedded),
        }
    }
}

/// Make an older version current again. No version is deleted; the search
/// text becomes that version's page text. The current version itself is
/// `Conflict("already_current")`; an unknown one `NotFound`.
pub async fn rollback(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    version: i64,
) -> Result<(), ServiceError> {
    // A post `actor` may not edit is refused before its files are read.
    editable(actor, repo::posts::find(&parts.db.read, post_id).await?)?;
    let row = repo::html_posts::find(&parts.db.read, post_id, version)
        .await?
        .ok_or(ServiceError::NotFound)?;
    let entry = version_dir(&parts.pages_dir, post_id, version).join(&row.entry_file);
    let page = tokio::fs::read(&entry)
        .await
        .with_context(|| format!("cannot read {}", entry.display()))?;
    let text = tokio::task::spawn_blocking(move || page_text(&page).text)
        .await
        .map_err(internal)?;

    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_html_post(&mut tx, actor, post_id).await?;
    let row = repo::html_posts::find(&mut *tx, post_id, version)
        .await?
        .ok_or(ServiceError::NotFound)?;
    if post.current_html_version_id == Some(row.id) {
        return Err(ServiceError::Conflict("already_current"));
    }
    let previous = match post.current_html_version_id {
        Some(id) => repo::html_posts::find_by_id(&mut *tx, id)
            .await?
            .map(|v| v.version),
        None => None,
    };
    repo::posts::set_current_html_version(&mut *tx, post_id, row.id).await?;
    index(&mut tx, &post, &text).await?;
    posts::audit(
        &mut tx,
        Some(actor.id),
        "post.html_rolled_back",
        post_id,
        json!({ "version": version, "previous": previous }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    Ok(())
}

/// Every version of an HTML post, newest first. `NotFound` for a text
/// post, a missing one or one `actor` may not see; a trashed post still
/// lists its versions.
pub async fn versions(
    db: &Db,
    actor: &User,
    post_id: i64,
) -> Result<Vec<HtmlVersion>, ServiceError> {
    let post = repo::posts::find(&db.read, post_id)
        .await?
        .filter(|p| p.kind == "html")
        .ok_or(ServiceError::NotFound)?;
    posts::check_visible(actor, &post)?;
    Ok(repo::html_posts::list(&db.read, post_id)
        .await?
        .into_iter()
        .map(|row| HtmlVersion::from_row(row, post.current_html_version_id))
        .collect())
}

/// Version `version` of HTML post `post_id`, whatever the post's status
/// (for signed previews: the signed link is the permission, so no user is
/// checked). `None` when either does not exist.
pub async fn find_version(
    db: &Db,
    post_id: i64,
    version: i64,
) -> Result<Option<HtmlVersion>, ServiceError> {
    let Some(post) = repo::posts::find(&db.read, post_id)
        .await?
        .filter(|p| p.kind == "html")
    else {
        return Ok(None);
    };
    Ok(repo::html_posts::find(&db.read, post_id, version)
        .await?
        .map(|row| HtmlVersion::from_row(row, post.current_html_version_id)))
}

/// Version `version` of post `post_id` when the public may read it: the
/// post is a published HTML post, not in the trash, and this is its
/// current version. `None` otherwise.
pub async fn public_version(
    db: &Db,
    post_id: i64,
    version: i64,
) -> Result<Option<PublicVersion>, ServiceError> {
    let Some(post) = repo::posts::find(&db.read, post_id).await? else {
        return Ok(None);
    };
    if post.kind != "html" || post.status != "published" || post.deleted_at.is_some() {
        return Ok(None);
    }
    Ok(repo::html_posts::find(&db.read, post_id, version)
        .await?
        .filter(|row| post.current_html_version_id == Some(row.id))
        .map(|row| PublicVersion {
            version: HtmlVersion::from_row(row, post.current_html_version_id),
            special: post.special(),
        }))
}

/// Choose how an HTML post is shown.
pub async fn set_display_mode(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    mode: DisplayMode,
) -> Result<(), ServiceError> {
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_html_post(&mut tx, actor, post_id).await?;
    if mode == DisplayMode::Fullscreen {
        posts::refuse_special(&post)?;
    }
    if post.display_mode == mode.as_str() {
        return Ok(());
    }
    repo::posts::set_display_mode(&mut *tx, post_id, mode.as_str()).await?;
    posts::audit(
        &mut tx,
        Some(actor.id),
        "post.display_mode_changed",
        post_id,
        json!({ "mode": mode.as_str() }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    Ok(())
}

/// Remove the files of a purged HTML post (after its rows are gone), off
/// the async threads.
pub(crate) async fn remove_files(pages_dir: &Path, post_id: i64) {
    let dir = post_dir(pages_dir, post_id);
    if let Err(err) = tokio::task::spawn_blocking(move || staging::remove_dir(&dir)).await {
        tracing::warn!(post_id, error = %err, "cannot remove the files of a purged post");
    }
}

/// Remove the folders of versions `versions` of post `post_id` (after
/// their rows are gone), off the async threads.
pub(crate) async fn remove_version_files(pages_dir: &Path, post_id: i64, versions: Vec<i64>) {
    if versions.is_empty() {
        return;
    }
    let dirs: Vec<PathBuf> = versions
        .into_iter()
        .map(|v| version_dir(pages_dir, post_id, v))
        .collect();
    let removed = tokio::task::spawn_blocking(move || {
        for dir in &dirs {
            staging::remove_dir(dir);
        }
    })
    .await;
    if let Err(err) = removed {
        tracing::warn!(post_id, error = %err, "cannot remove the folders of old versions");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_modes_round_trip() {
        for mode in [DisplayMode::Embedded, DisplayMode::Fullscreen] {
            assert_eq!(DisplayMode::parse(mode.as_str()), Some(mode));
        }
    }
}
