//! What readers see: a published post, its neighbours, the lists by
//! date, tag and search, the feed and the sitemap.

use crate::db::Db;
use crate::render::doc::Heading;
use crate::repo;
use crate::services::ServiceError;
use crate::services::html_posts::{self, HtmlView};
use crate::services::search::fts_query;

use super::listing::{MAX_PER_PAGE, Page, PostListItem, paging};
use super::preview::current_html_version;
use super::{Post, Tag};

/// A published post, ready for the theme.
#[derive(Clone, Debug, serde::Serialize)]
pub struct PublicPost {
    pub id: i64,
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub published_at: String,
    /// Sanitised HTML from `render::doc`; empty for an HTML post (the web
    /// layer frames `html`).
    pub body_html: String,
    /// Plain text of the body, for the feed's description fallback; for an
    /// HTML post the stored excerpt of its current version.
    #[serde(skip)]
    pub body_text: String,
    pub fonts: Vec<String>,
    pub tags: Vec<Tag>,
    /// h2 and h3 headings in document order.
    pub outline: Vec<Heading>,
    /// Estimated reading time, at least 1.
    pub reading_minutes: u32,
    /// `text` or `html`.
    pub kind: String,
    /// For an HTML post: the current version to frame and the display mode.
    pub html: Option<HtmlView>,
}

/// Words read per minute for `reading_minutes`.
const WORDS_PER_MINUTE: u32 = 200;

/// A published post by slug; `None` for drafts, scheduled and trashed posts.
pub async fn published_by_slug(db: &Db, slug: &str) -> Result<Option<PublicPost>, ServiceError> {
    let Some(post) = repo::posts::find_by_slug(&db.read, slug).await? else {
        return Ok(None);
    };
    if post.status != "published" || post.deleted_at.is_some() {
        return Ok(None);
    }
    Ok(Some(public_post(db, post).await?))
}

/// The About page while it is published; `None` otherwise.
pub async fn published_about(db: &Db) -> Result<Option<PublicPost>, ServiceError> {
    published(db, repo::about::find_post(&db.read).await?).await
}

/// The portfolio while it is published; `None` otherwise.
pub async fn published_portfolio(db: &Db) -> Result<Option<PublicPost>, ServiceError> {
    published(db, repo::portfolio::find_post(&db.read).await?).await
}

async fn published(db: &Db, page: Option<Post>) -> Result<Option<PublicPost>, ServiceError> {
    let published = page.filter(|post| post.status == "published" && post.deleted_at.is_none());
    match published {
        Some(post) => Ok(Some(public_post(db, post).await?)),
        None => Ok(None),
    }
}

/// The theme's view of a published post.
async fn public_post(db: &Db, post: repo::posts::PostRow) -> Result<PublicPost, ServiceError> {
    if post.kind == "html" {
        let row = current_html_version(db, &post).await?;
        let tags = repo::tags::for_post(&db.read, post.id).await?;
        let html = HtmlView::new(&post, &row);
        return Ok(html_public_post(
            PostFields {
                id: post.id,
                slug: post.slug,
                title: post.title,
                summary: post.summary,
                published_at: post.published_at,
            },
            html,
            row.excerpt,
            row.word_count,
            tags,
        ));
    }
    let revision_id = post
        .current_revision_id
        .ok_or_else(|| anyhow::anyhow!("post {} has no current revision", post.id))?;
    let revision = repo::revisions::find(&db.read, revision_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("revision {revision_id} missing"))?;
    let tags = repo::tags::for_post(&db.read, post.id).await?;
    Ok(build_public_post(
        PostFields {
            id: post.id,
            slug: post.slug,
            title: post.title,
            summary: post.summary,
            published_at: post.published_at,
        },
        RevisionFields {
            id: revision.id,
            body_html: revision.body_html,
            body_text: revision.body_text,
            fonts_used: &revision.fonts_used,
            outline_json: &revision.outline_json,
            word_count: revision.word_count,
        },
        tags,
    ))
}

/// The post columns a [`PublicPost`] is built from.
struct PostFields {
    id: i64,
    slug: Option<String>,
    title: String,
    summary: String,
    published_at: Option<String>,
}

/// The revision columns a [`PublicPost`] is built from.
struct RevisionFields<'a> {
    id: i64,
    body_html: String,
    body_text: String,
    fonts_used: &'a str,
    outline_json: &'a str,
    word_count: i64,
}

/// The one place a [`PublicPost`] is assembled, so a post page and the feed
/// cannot drift apart.
fn build_public_post(post: PostFields, revision: RevisionFields<'_>, tags: Vec<Tag>) -> PublicPost {
    PublicPost {
        id: post.id,
        slug: post.slug.unwrap_or_default(),
        title: post.title,
        summary: post.summary,
        published_at: post.published_at.unwrap_or_default(),
        body_html: revision.body_html,
        body_text: revision.body_text,
        fonts: serde_json::from_str(revision.fonts_used).unwrap_or_default(),
        tags,
        outline: parse_outline(revision.outline_json, revision.id),
        reading_minutes: reading_minutes(revision.word_count),
        kind: "text".to_string(),
        html: None,
    }
}

/// The [`PublicPost`] of an HTML post: no body (the web layer frames
/// `html`), its excerpt as the plain text, no fonts or outline.
fn html_public_post(
    post: PostFields,
    html: HtmlView,
    excerpt: String,
    word_count: i64,
    tags: Vec<Tag>,
) -> PublicPost {
    PublicPost {
        id: post.id,
        slug: post.slug.unwrap_or_default(),
        title: post.title,
        summary: post.summary,
        published_at: post.published_at.unwrap_or_default(),
        body_html: String::new(),
        body_text: excerpt,
        fonts: Vec::new(),
        tags,
        outline: Vec::new(),
        reading_minutes: reading_minutes(word_count),
        kind: "html".to_string(),
        html: Some(html),
    }
}

/// Estimated reading time for `word_count` words, at least 1.
pub(super) fn reading_minutes(word_count: i64) -> u32 {
    u32::try_from(word_count)
        .unwrap_or(0)
        .div_ceil(WORDS_PER_MINUTE)
        .max(1)
}

/// A link to another post.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PostLink {
    pub slug: String,
    pub title: String,
}

/// The published posts just before and after this one, by
/// `(published_at, id)`: `(older, newer)`. Drafts, scheduled and trashed
/// posts are skipped; a post that is not public has no neighbours.
pub async fn neighbours(
    db: &Db,
    id: i64,
) -> Result<(Option<PostLink>, Option<PostLink>), ServiceError> {
    let link =
        |found: Option<(String, String)>| found.map(|(slug, title)| PostLink { slug, title });
    let older = repo::posts::neighbour(&db.read, id, true).await?;
    let newer = repo::posts::neighbour(&db.read, id, false).await?;
    Ok((link(older), link(newer)))
}

/// The newest published posts for the feed, newest first; `limit` is
/// clamped to 1..=50.
pub async fn latest_for_feed(db: &Db, limit: u32) -> Result<Vec<PublicPost>, ServiceError> {
    let limit = i64::from(limit.clamp(1, MAX_PER_PAGE));
    let rows = repo::posts::latest_published(&db.read, limit).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let fields = PostFields {
                id: row.id,
                slug: row.slug,
                title: row.title,
                summary: row.summary,
                published_at: row.published_at,
            };
            match (row.html_version, row.html_entry) {
                (Some(version), Some(entry)) if row.kind == "html" => {
                    let html = HtmlView {
                        post_id: row.id,
                        version,
                        entry,
                        mode: html_posts::DisplayMode::parse(&row.display_mode)
                            .unwrap_or(html_posts::DisplayMode::Embedded),
                    };
                    html_public_post(fields, html, row.body_text, row.word_count, row.tags)
                }
                _ => build_public_post(
                    fields,
                    RevisionFields {
                        id: row.revision_id.unwrap_or_default(),
                        body_html: row.body_html,
                        body_text: row.body_text,
                        fonts_used: &row.fonts_used,
                        outline_json: &row.outline_json,
                        word_count: row.word_count,
                    },
                    row.tags,
                ),
            }
        })
        .collect())
}

/// The outline stored with a revision. Corrupt JSON gives an empty outline
/// (the page still renders) and a warning naming the revision.
pub(super) fn parse_outline(json: &str, revision_id: i64) -> Vec<Heading> {
    serde_json::from_str(json).unwrap_or_else(|error| {
        tracing::warn!(revision_id, %error, "stored outline is not valid JSON");
        Vec::new()
    })
}

/// One URL of the sitemap.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SitemapEntry {
    pub slug: String,
    pub updated_at: String,
}

/// Every published post, newest first.
pub async fn sitemap_entries(db: &Db) -> Result<Vec<SitemapEntry>, ServiceError> {
    Ok(repo::posts::sitemap(&db.read)
        .await?
        .into_iter()
        .map(|(slug, updated_at)| SitemapEntry { slug, updated_at })
        .collect())
}

/// The newest `updated_at` among published posts, for the feed's
/// `lastBuildDate`.
pub async fn last_change(db: &Db) -> Result<Option<String>, ServiceError> {
    Ok(repo::posts::last_change(&db.read).await?)
}

/// Published posts, newest first.
pub async fn list_published(
    db: &Db,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    let (page, per_page, limit, offset) = paging(page, per_page);
    let (items, total) = repo::posts::list_published(&db.read, None, limit, offset).await?;
    Ok(Page {
        items,
        total,
        page,
        per_page,
    })
}

/// Published posts with a tag; `None` when the tag does not exist or no
/// published post uses it (so drafts do not reveal their tags).
pub async fn list_published_by_tag(
    db: &Db,
    tag_slug: &str,
    page: u32,
    per_page: u32,
) -> Result<Option<(Tag, Page<PostListItem>)>, ServiceError> {
    let Some(tag) = repo::tags::find_by_slug(&db.read, tag_slug).await? else {
        return Ok(None);
    };
    let (page, per_page, limit, offset) = paging(page, per_page);
    let (items, total) = repo::posts::list_published(&db.read, Some(tag.id), limit, offset).await?;
    if total == 0 {
        return Ok(None);
    }
    Ok(Some((
        tag,
        Page {
            items,
            total,
            page,
            per_page,
        },
    )))
}

/// Search published posts, ignoring accents. Anything a reader types is
/// safe: it never reaches FTS5 as query syntax.
pub async fn search_published(
    db: &Db,
    query: &str,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    let (page, per_page, limit, offset) = paging(page, per_page);
    let Some(fts) = fts_query(query) else {
        return Ok(Page {
            items: Vec::new(),
            total: 0,
            page,
            per_page,
        });
    };
    let (ids, total) = repo::posts::search(&db.read, &fts, true, true, None, limit, offset).await?;
    let items = repo::posts::list_by_ids(&db.read, &ids).await?;
    Ok(Page {
        items,
        total,
        page,
        per_page,
    })
}
