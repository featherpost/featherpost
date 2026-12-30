//! An HTML upload as the content of the About page or the portfolio: the
//! next version of an HTML page, or a new HTML post when there is no page
//! or an About page written as text.

use std::path::Path;

use serde_json::{Value, json};
use tokio::sync::SemaphorePermit;

use crate::repo;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::posts;
use crate::services::posts::Special;
use crate::services::posts::special::{Stated, find_page, take_over, title_after};
use crate::services::users::User;
use crate::services::{ServiceError, staging};

use super::edit::editable_html_post;
use super::upload::{Source, Staged, add_staged, commit, index, stage, title_from_name};
use super::{HtmlParts, post_dir};

/// Make the upload at `path` the content of `page`, with the entry page
/// `entry` when given. `detail` is kept in the audit row under `import`.
/// The page's `<title>` or the file name is used only while the page has no
/// title. The page cache is the caller's to clear. Returns the page's post
/// ID and the upload slot `permit`, as `create_from_path` does.
#[expect(
    clippy::too_many_arguments,
    reason = "the parts of one upload, as for a post"
)]
pub(crate) async fn put_page(
    parts: &HtmlParts<'_>,
    actor: &User,
    page: Special,
    permit: SemaphorePermit<'static>,
    upload_name: &str,
    path: &Path,
    entry: Option<&str>,
    detail: Value,
) -> Result<(i64, SemaphorePermit<'static>), ServiceError> {
    // Refused before anything is unpacked.
    access::require(actor, Perm::BlogManage)?;
    access::require(actor, Perm::HtmlPostUpload)?;
    let source = Source::File(path.to_path_buf());
    let (staged, permit) = stage(&parts.pages_dir, upload_name, source, entry, permit).await?;
    let result = put_staged(parts, actor, page, upload_name, &staged, detail).await;
    if result.is_err() {
        let tmp = staged.tmp;
        // Cleanup only: a folder left behind goes with the next sweep.
        let _ = tokio::task::spawn_blocking(move || staging::remove_dir(&tmp)).await;
    }
    result.map(|id| (id, permit))
}

async fn put_staged(
    parts: &HtmlParts<'_>,
    actor: &User,
    special: Special,
    upload_name: &str,
    staged: &Staged,
    detail: Value,
) -> Result<i64, ServiceError> {
    let fallback = staged
        .title
        .clone()
        .unwrap_or_else(|| title_from_name(upload_name));
    let stated = Stated {
        title: None,
        summary: None,
        fallback_title: &fallback,
    };
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    // The one write connection serialises uploads, so the page read here is
    // the page until the commit.
    let (id, is_new) = match find_page(&mut tx, special).await? {
        Some(page) if page.kind == "html" => (page.id, false),
        _ => {
            let id = repo::posts::insert_html(&mut *tx, actor.id).await?;
            take_over(&mut tx, actor, special, id, &stated).await?;
            (id, true)
        }
    };
    let mut page = editable_html_post(&mut tx, actor, id).await?;
    let title = title_after(Some(&page), &stated);
    if title != page.title {
        repo::posts::set_meta(&mut *tx, id, title, &page.summary, None).await?;
        page.title = title.to_string();
    }
    index(&mut tx, &page, &staged.text).await?;
    let added = add_staged(&mut tx, &parts.pages_dir, actor, id, staged).await?;
    // From here a failure removes what was moved: the whole folder of a new
    // post, else the version's.
    let written = if is_new {
        post_dir(&parts.pages_dir, id)
    } else {
        added.dir
    };
    let recorded = async {
        let (name, version) = (Some(upload_name), Some(added.id));
        match special {
            Special::About => repo::about::set_source(&mut *tx, name, version).await?,
            Special::Portfolio => repo::portfolio::set_source(&mut *tx, name, version).await?,
        }
        let action = if is_new {
            "post.created"
        } else {
            "post.html_version_added"
        };
        let detail = json!({
            "kind": "html",
            "version": added.version,
            "sha256": staged.sha256,
            "import": detail,
        });
        posts::audit(&mut tx, Some(actor.id), action, id, detail).await
    }
    .await;
    if let Err(err) = recorded {
        // Cleanup only: a folder without its row is replaced or swept later.
        let _ = tokio::task::spawn_blocking(move || staging::remove_dir(&written)).await;
        return Err(err);
    }
    commit(tx, &written).await?;
    Ok(id)
}
