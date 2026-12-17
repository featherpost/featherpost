//! The library pages: images by use and search, newest first, and the
//! posts that use an image.

use anyhow::Context;
use serde::Serialize;

use super::LibraryError;
use crate::db::Db;
use crate::repo;
use crate::repo::media::{LibraryRow, Usage};
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::media;
use crate::services::posts::{AuthorFilter, Page};
use crate::services::users::User;

/// Images on one page of the library.
pub const PER_PAGE: u32 = 60;
/// Posts listed under "Used in" (then "and N more").
pub const USED_BY_MAX: i64 = 10;

/// Which images a page lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    All,
    Used,
    Unused,
}

/// What a page of the library shows.
#[derive(Clone, Debug)]
pub struct Filter {
    pub kind: Kind,
    /// Search text, matched in the file name and the alt text (any case).
    pub q: Option<String>,
    /// Starts at 1; past the end means the last page.
    pub page: u32,
}

/// A variant of an image, from the `variants` JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Variant {
    pub w: u32,
    pub h: u32,
    pub bytes: u64,
}

/// An image of the library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MediaRow {
    pub id: i64,
    /// `aa/<sha256>.<ext>` under the media folder.
    pub path: String,
    /// `/media/<path>`.
    pub url: String,
    /// The smallest variant once made, else the original.
    pub thumb_url: String,
    pub mime: String,
    /// The stored file, without its variants.
    pub size_bytes: u64,
    /// Displayed size.
    pub width: i64,
    pub height: i64,
    /// The file name it was first uploaded with.
    pub name: String,
    pub alt: String,
    pub created_at: String,
    /// `None` until the media job processed it.
    pub variants: Option<Vec<Variant>>,
    /// Why there are no variants, or `clean` when the metadata could not
    /// be removed.
    pub variant_error: Option<String>,
    pub clean: bool,
    pub used: bool,
    /// Who uploaded it first, if known.
    pub uploaded_by: Option<i64>,
}

impl From<LibraryRow> for MediaRow {
    fn from(row: LibraryRow) -> Self {
        let variants: Option<Vec<Variant>> = row
            .variants
            .as_deref()
            .map(|json| serde_json::from_str(json).unwrap_or_default());
        let url = media::media_url(&row.path);
        let thumb_url = variants
            .as_ref()
            .and_then(|v| v.iter().min_by_key(|v| v.w))
            .map_or_else(
                || url.clone(),
                |v| media::media_url(&media::variant_path(&row.path, v.w)),
            );
        Self {
            id: row.id,
            url,
            thumb_url,
            path: row.path,
            mime: row.mime,
            size_bytes: u64::try_from(row.size_bytes).unwrap_or_default(),
            width: row.width,
            height: row.height,
            name: row.original_name,
            alt: row.alt,
            created_at: row.created_at,
            variants,
            variant_error: row.variant_error,
            clean: row.clean,
            used: row.used,
            uploaded_by: row.uploaded_by,
        }
    }
}

/// A post that uses an image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PostRef {
    pub id: i64,
    pub title: String,
    /// `text` or `html`.
    pub kind: String,
}

fn usage(kind: Kind) -> Usage {
    match kind {
        Kind::All => Usage::All,
        Kind::Used => Usage::Used,
        Kind::Unused => Usage::Unused,
    }
}

/// `%text%` for `LIKE … ESCAPE '\'`, with `\`, `%` and `_` taken literally.
fn like_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('%');
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// One page of images matching `filter`, newest first. A page past the end
/// is the last page.
pub async fn list(db: &Db, filter: &Filter) -> Result<Page<MediaRow>, LibraryError> {
    let pattern = filter
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(like_pattern);
    let usage = usage(filter.kind);
    let total = repo::media::count(&db.read, usage, pattern.as_deref()).await?;
    let per_page = i64::from(PER_PAGE);
    let pages = u32::try_from((total + per_page - 1) / per_page)
        .unwrap_or(u32::MAX)
        .max(1);
    let page = filter.page.clamp(1, pages);
    let rows = repo::media::list(
        &db.read,
        usage,
        pattern.as_deref(),
        per_page,
        i64::from(page - 1) * per_page,
    )
    .await?;
    Ok(Page {
        items: rows.into_iter().map(MediaRow::from).collect(),
        total,
        page,
        per_page: PER_PAGE,
    })
}

/// How many images there are and their bytes on disk, variants included.
pub async fn summary(db: &Db) -> Result<(i64, u64), LibraryError> {
    let (count, bytes) = repo::media::totals(&db.read).await?;
    Ok((count, u64::try_from(bytes).unwrap_or_default()))
}

/// The image `id`, if any.
pub async fn get(db: &Db, id: i64) -> Result<Option<MediaRow>, LibraryError> {
    Ok(repo::media::library_row(&db.read, id)
        .await?
        .map(MediaRow::from))
}

/// Up to `limit` posts using image `id` and how many there are in all,
/// among the posts `actor` may see (an author: their own; `None`: the
/// system, every post).
pub async fn used_by(
    db: &Db,
    actor: Option<&User>,
    id: i64,
    limit: i64,
) -> anyhow::Result<(Vec<PostRef>, i64)> {
    let author_id = actor.and_then(|actor| AuthorFilter::Any.author_id(actor));
    let mut conn = db.read.acquire().await.context("cannot read media use")?;
    // The system (no actor) sees every post, the About page included.
    let about = actor.is_none_or(|actor| access::can(actor, Perm::BlogManage));
    let (posts, total) = repo::media::used_by(&mut conn, id, author_id, limit, about).await?;
    let posts = posts
        .into_iter()
        .map(|p| PostRef {
            id: p.id,
            title: p.title,
            kind: p.kind,
        })
        .collect();
    Ok((posts, total))
}

/// Whether a post `actor` may not open uses image `id`. Only that is told,
/// never which post.
pub async fn used_out_of_sight(db: &Db, actor: &User, id: i64) -> anyhow::Result<bool> {
    let (_, seen) = used_by(db, Some(actor), id, 0).await?;
    let (_, all) = used_by(db, None, id, 0).await?;
    Ok(all > seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_patterns_take_wildcards_literally() {
        assert_eq!(like_pattern("beach"), "%beach%");
        assert_eq!(like_pattern("50%_off\\"), "%50\\%\\_off\\\\%");
    }
}
