//! The admin post list and search, and the paging the public lists share.

use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::search::fts_query;
use crate::services::users::User;

pub use crate::repo::posts::PostListRow as PostListItem;

pub(super) const MAX_PER_PAGE: u32 = 50;

/// One page of results. `page` starts at 1.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub page: u32,
    pub per_page: u32,
}

impl<T> Page<T> {
    /// Number of pages (at least 1).
    pub fn pages(&self) -> u32 {
        let per_page = i64::from(self.per_page.max(1));
        u32::try_from((self.total + per_page - 1) / per_page)
            .unwrap_or(u32::MAX)
            .max(1)
    }
}

/// Which posts the admin list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminFilter {
    /// Every post not in the trash.
    All,
    Drafts,
    Scheduled,
    Published,
    /// Every uploaded HTML post not in the trash.
    Html,
    Trash,
}

/// Whose posts the admin list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorFilter {
    /// Everybody's.
    Any,
    /// The acting user's.
    Mine,
    /// One user's.
    User(i64),
}

impl AuthorFilter {
    /// The author to filter on for `actor`: someone who may not edit
    /// anybody's posts only ever sees their own.
    pub(crate) fn author_id(self, actor: &User) -> Option<i64> {
        if !access::can(actor, Perm::PostEditAny) {
            return Some(actor.id);
        }
        match self {
            AuthorFilter::Any => None,
            AuthorFilter::Mine => Some(actor.id),
            AuthorFilter::User(id) => Some(id),
        }
    }
}

/// Clamp paging input: page from 1, 1 to 50 per page. Returns
/// (page, per_page, limit, offset).
pub(super) fn paging(page: u32, per_page: u32) -> (u32, u32, i64, i64) {
    let page = page.max(1);
    let per_page = per_page.clamp(1, MAX_PER_PAGE);
    let offset = (i64::from(page) - 1) * i64::from(per_page);
    (page, per_page, i64::from(per_page), offset)
}

/// One page of the admin list for `actor`: `filter` chooses the tab,
/// `author` whose posts (an author always gets only their own).
pub async fn list_admin(
    db: &Db,
    actor: &User,
    filter: AdminFilter,
    author: AuthorFilter,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    list_admin_tagged(db, actor, filter, author, None, page, per_page).await
}

/// The tags the filter of the admin list offers `actor`: those on posts
/// they may see.
pub async fn admin_tags(
    db: &Db,
    actor: &User,
) -> Result<Vec<crate::repo::tags::Tag>, ServiceError> {
    let author_id = AuthorFilter::Any.author_id(actor);
    Ok(repo::tags::used_in_admin(&db.read, author_id).await?)
}

/// [`list_admin`], only the posts with tag `tag_id` when given.
pub async fn list_admin_tagged(
    db: &Db,
    actor: &User,
    filter: AdminFilter,
    author: AuthorFilter,
    tag_id: Option<i64>,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    let author_id = author.author_id(actor);
    let (page, per_page, limit, offset) = paging(page, per_page);
    let (status, trashed, kind) = match filter {
        AdminFilter::All => (None, false, None),
        AdminFilter::Drafts => (Some("draft"), false, None),
        AdminFilter::Scheduled => (Some("scheduled"), false, None),
        AdminFilter::Published => (Some("published"), false, None),
        AdminFilter::Html => (None, false, Some("html")),
        AdminFilter::Trash => (None, true, None),
    };
    let (items, total) = repo::posts::list_admin(
        &db.read,
        status,
        trashed,
        author_id,
        kind,
        tag_id,
        limit,
        offset,
        access::can(actor, Perm::BlogManage),
    )
    .await?;
    Ok(Page {
        items,
        total,
        page,
        per_page,
    })
}

/// Search the posts `actor` may see by title, summary and text, ignoring
/// accents, among those of `author` (an author always searches only their
/// own). Drafts and scheduled posts are included, the trash is not.
pub async fn search_admin(
    db: &Db,
    actor: &User,
    query: &str,
    author: AuthorFilter,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    let author_id = author.author_id(actor);
    let (page, per_page, limit, offset) = paging(page, per_page);
    let Some(fts) = fts_query(query) else {
        return Ok(Page {
            items: Vec::new(),
            total: 0,
            page,
            per_page,
        });
    };
    let (ids, total) =
        repo::posts::search(&db.read, &fts, false, true, author_id, limit, offset).await?;
    let items = repo::posts::list_by_ids(&db.read, &ids).await?;
    Ok(Page {
        items,
        total,
        page,
        per_page,
    })
}
