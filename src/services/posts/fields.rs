//! Writing a revision and the post's fields: title, tags, slug, summary
//! and cover checked, the document rendered, the outline and fonts kept.

use serde_json::json;
use sqlx::SqliteConnection;

use crate::render::doc::{self, Rendered};
use crate::repo;
use crate::repo::revisions::NewRevision;
use crate::services::ServiceError;
use crate::services::media;
use crate::services::search::fold_d;
use crate::services::slugs::{MAX_SLUG_LEN, slugify, valid_slug};
use crate::services::users::User;

use super::checks::audit;
use super::edit::Draft;
use super::{MAX_SUMMARY_CHARS, MAX_TAG_CHARS, MAX_TAGS, MAX_TITLE_CHARS, Post};

/// The shared body of `save` and `restore_revision`; `tags: None` keeps the
/// post's tags. `import_source` names the upload the content came from, if
/// any. Returns the new revision's ID.
pub(super) async fn save_in(
    tx: &mut SqliteConnection,
    actor: &User,
    post: &Post,
    draft: &Draft<'_>,
    tags: Option<&[&str]>,
    import_source: Option<&str>,
) -> Result<i64, ServiceError> {
    let meta = check_meta(
        tx,
        post,
        &Meta {
            title: draft.title,
            summary: draft.summary,
            slug: draft.slug,
            tags,
        },
    )
    .await?;
    // A special page has no cover.
    let cover = if post.special().is_some() {
        None
    } else {
        draft.cover_media_id
    };
    check_cover(tx, cover).await?;
    let rendered = render(draft.content_json)?;
    let fonts = fonts_json(&rendered);
    let outline = outline_json(&rendered);

    let revision = repo::revisions::insert_with_source(
        &mut *tx,
        &new_revision(
            post.id,
            &meta.title,
            draft.content_json,
            &rendered,
            &fonts,
            &outline,
            actor,
        ),
        import_source,
    )
    .await?;
    repo::revisions::delete_autosave(&mut *tx, post.id).await?;
    repo::posts::set_current_revision(&mut *tx, post.id, revision).await?;
    media::sync_refs(tx, post.id, draft.content_json).await?;
    write_cover(tx, actor, post, cover).await?;
    write_meta(tx, post.id, &meta).await?;
    repo::posts::index(
        &mut *tx,
        post.id,
        &fold_d(&meta.title),
        &fold_d(&meta.summary),
        &fold_d(&rendered.text),
    )
    .await?;
    Ok(revision)
}

/// A cover must be an image of the library.
pub(super) async fn check_cover(
    tx: &mut SqliteConnection,
    cover: Option<i64>,
) -> Result<(), ServiceError> {
    match cover {
        Some(id) if !repo::media::exists(&mut *tx, id).await? => {
            Err(ServiceError::InvalidInput("error.post_cover"))
        }
        _ => Ok(()),
    }
}

/// Give `post` the cover `cover` (checked). A new cover is recorded as a
/// use of the image, like an image in the text, and the reference stays
/// when the cover is removed or changed (as for every reference while the
/// post exists). A change is audited as `post.meta_saved` with
/// `cover_media_id`.
pub(super) async fn write_cover(
    tx: &mut SqliteConnection,
    actor: &User,
    post: &Post,
    cover: Option<i64>,
) -> Result<(), ServiceError> {
    if post.cover_media_id == cover {
        return Ok(());
    }
    if let Some(media_id) = cover {
        repo::media::add_ref(&mut *tx, post.id, media_id).await?;
    }
    repo::posts::set_cover(&mut *tx, post.id, cover).await?;
    audit(
        tx,
        Some(actor.id),
        "post.meta_saved",
        post.id,
        json!({ "cover_media_id": cover }),
    )
    .await
}

/// The details a save may change, as sent. Shared by text posts and HTML
/// posts so both check them the same way.
pub(crate) struct Meta<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    /// A slug typed by the admin; `None` keeps the current one (or derives
    /// one from the title while there is none).
    pub slug: Option<&'a str>,
    /// `None` keeps the post's tags.
    pub tags: Option<&'a [&'a str]>,
}

/// [`Meta`] once checked: trimmed, the slug chosen, tags as (slug, name).
pub(crate) struct CheckedMeta {
    pub title: String,
    pub summary: String,
    pub slug: Option<String>,
    pub tags: Option<Vec<(String, String)>>,
}

/// Check the details `meta` would give `post`: title length (and a title
/// at all once the post is not a draft), summary length, tags, and a
/// typed slug's form and that no other post uses it.
pub(crate) async fn check_meta(
    tx: &mut SqliteConnection,
    post: &Post,
    meta: &Meta<'_>,
) -> Result<CheckedMeta, ServiceError> {
    let title = valid_title(meta.title)?;
    // Readers see published posts and will see scheduled ones: keep a title.
    if title.is_empty() && post.status != "draft" {
        return Err(ServiceError::InvalidInput("error.post_title_required"));
    }
    let summary = meta.summary.trim();
    if summary.chars().count() > MAX_SUMMARY_CHARS {
        return Err(ServiceError::InvalidInput("error.post_summary"));
    }
    // A special page has no slug and no tags: whatever is sent is dropped.
    if post.special().is_some() {
        return Ok(CheckedMeta {
            title: title.to_string(),
            summary: summary.to_string(),
            slug: None,
            tags: None,
        });
    }
    let tags = meta.tags.map(valid_tags).transpose()?;
    let slug = match meta.slug {
        Some(slug) => {
            if !valid_slug(slug) {
                return Err(ServiceError::InvalidInput("error.post_slug"));
            }
            if repo::posts::slug_taken(&mut *tx, slug, Some(post.id)).await? {
                return Err(ServiceError::Conflict("slug_taken"));
            }
            Some(slug.to_string())
        }
        None => match &post.slug {
            Some(slug) => Some(slug.clone()),
            None => derive_slug(tx, title, post.id).await?,
        },
    };
    Ok(CheckedMeta {
        title: title.to_string(),
        summary: summary.to_string(),
        slug,
        tags,
    })
}

/// Store checked details: title, summary, slug and, when given, the tags.
pub(crate) async fn write_meta(
    tx: &mut SqliteConnection,
    id: i64,
    meta: &CheckedMeta,
) -> Result<(), ServiceError> {
    repo::posts::set_meta(
        &mut *tx,
        id,
        &meta.title,
        &meta.summary,
        meta.slug.as_deref(),
    )
    .await?;
    if let Some(tags) = &meta.tags {
        let mut ids = Vec::with_capacity(tags.len());
        for (slug, name) in tags {
            ids.push(repo::tags::upsert(&mut *tx, slug, name).await?);
        }
        repo::tags::set_for_post(tx, id, &ids).await?;
    }
    Ok(())
}

/// A free slug derived from the title: `base`, `base-2` … `base-99`, then
/// `base-{id}`. `None` when the title gives no slug.
pub(crate) async fn derive_slug(
    tx: &mut SqliteConnection,
    title: &str,
    id: i64,
) -> Result<Option<String>, ServiceError> {
    let base = slugify(title);
    if base.is_empty() {
        return Ok(None);
    }
    for n in 1..=100 {
        let candidate = if n == 1 {
            base.clone()
        } else if n < 100 {
            with_suffix(&base, &n.to_string())
        } else {
            with_suffix(&base, &id.to_string())
        };
        if !repo::posts::slug_taken(&mut *tx, &candidate, Some(id)).await? {
            return Ok(Some(candidate));
        }
    }
    Err(ServiceError::Conflict("slug_taken"))
}

/// `base-suffix`, shortening `base` so the result stays within the limit.
fn with_suffix(base: &str, suffix: &str) -> String {
    let room = MAX_SLUG_LEN - suffix.len() - 1;
    let base = base[..base.len().min(room)].trim_end_matches('-');
    format!("{base}-{suffix}")
}

pub(super) fn valid_title(title: &str) -> Result<&str, ServiceError> {
    let title = title.trim();
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(ServiceError::InvalidInput("error.post_title"));
    }
    Ok(title)
}

/// Tag names as (slug, name), deduplicated by slug, first spelling wins.
/// Blank names and names without a usable slug are skipped.
fn valid_tags(names: &[&str]) -> Result<Vec<(String, String)>, ServiceError> {
    let mut tags: Vec<(String, String)> = Vec::new();
    for name in names {
        let name = name.trim();
        if name.chars().count() > MAX_TAG_CHARS {
            return Err(ServiceError::InvalidInput("error.post_tags"));
        }
        let slug = slugify(name);
        if slug.is_empty() || tags.iter().any(|(s, _)| *s == slug) {
            continue;
        }
        tags.push((slug, name.to_string()));
    }
    if tags.len() > MAX_TAGS {
        return Err(ServiceError::InvalidInput("error.post_tags"));
    }
    Ok(tags)
}

/// Render a document. One over the size limit gets its own message: the
/// writer has to shorten it, not fix it.
pub(super) fn render(content_json: &str) -> Result<Rendered, ServiceError> {
    doc::render(content_json).map_err(|err| match err {
        doc::DocError::TooLarge => ServiceError::InvalidInput("error.post_content_too_large"),
        doc::DocError::TooDeep | doc::DocError::Invalid => {
            ServiceError::InvalidInput("error.post_content")
        }
    })
}

pub(super) fn new_revision<'a>(
    post_id: i64,
    title: &'a str,
    content_json: &'a str,
    rendered: &'a Rendered,
    fonts: &'a str,
    outline: &'a str,
    actor: &User,
) -> NewRevision<'a> {
    NewRevision {
        post_id,
        title,
        content_json,
        body_html: &rendered.html,
        body_text: &rendered.text,
        fonts_used: fonts,
        word_count: rendered.word_count,
        outline_json: outline,
        author_id: actor.id,
    }
}

/// `outline_json` as stored: a JSON array of headings.
pub(super) fn outline_json(rendered: &Rendered) -> String {
    serde_json::to_string(&rendered.outline).unwrap_or_else(|_| "[]".to_string())
}

/// `fonts_used` as stored: a JSON array of font names.
pub(super) fn fonts_json(rendered: &Rendered) -> String {
    serde_json::to_string(&rendered.fonts).unwrap_or_else(|_| "[]".to_string())
}
