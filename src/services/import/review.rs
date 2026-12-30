//! Step 2: the report, a new entry file, missing images added.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Context;
use tokio::sync::SemaphorePermit;

use crate::repo;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::html_posts;
use crate::services::media;
use crate::services::posts::Special;
use crate::services::posts::special::{Stated, title_after};
use crate::services::users::User;
use crate::services::{ServiceError, staging};

use super::entry::{base_name, extension};
use super::lifecycle::load_open;
use super::session::{Caller, FILES, Meta, State};
use super::upload::finish_analysis;
use super::{
    ADD_EXTENSIONS, ImportParts, Kind, Outcome, PageChange, Report, ReportState, UploadFile,
    analyse, blocking, internal, session,
};
use super::{entry, images, refused};

/// The report of session `id`, or the draft it already became.
pub async fn report(
    parts: &ImportParts<'_>,
    actor: &User,
    id: &str,
) -> Result<ReportState, ServiceError> {
    let (tmp, caller, id) = (parts.tmp_dir.clone(), Caller::of(actor), id.to_string());
    let mut state = blocking(move || {
        let (dir, meta) = session::load(&tmp, caller, &id, jiff::Timestamp::now())?;
        match (meta.state, meta.created) {
            (State::Confirmed, Some(created)) => Ok(ReportState::Confirmed(created)),
            (State::Open, _) => Ok(ReportState::Open(Box::new(session::read_report(&dir)?))),
            _ => Err(ServiceError::NotFound),
        }
    })
    .await??;
    if let ReportState::Open(report) = &mut state
        && let Some(page) = report.target.page()
    {
        let change = page_change(parts, page, report).await?;
        report.title = Some(change.title.clone());
        report.change = Some(change);
    }
    Ok(state)
}

/// What confirming `report` would do to the special page as it is now.
async fn page_change(
    parts: &ImportParts<'_>,
    page: Special,
    report: &Report,
) -> Result<PageChange, ServiceError> {
    let page = match page {
        Special::About => repo::about::find_post(&parts.db.read).await?,
        Special::Portfolio => repo::portfolio::find_post(&parts.db.read).await?,
    };
    let own_title = report.title.as_deref().unwrap_or_default();
    let stated = Stated {
        title: report.title_stated.then_some(own_title),
        summary: None,
        fallback_title: own_title,
    };
    let title = title_after(page.as_ref(), &stated).to_string();
    let page_kind = page.as_ref().map(|page| match page.kind.as_str() {
        "html" => Kind::Html,
        _ => Kind::Markdown,
    });
    Ok(PageChange {
        title,
        published: page.is_some_and(|page| page.status == "published"),
        replaces_kind: page_kind.filter(|kind| *kind != report.kind),
    })
}

/// Make `entry` (one of the report's `candidates`) the entry file and
/// analyse again; the kind follows the file (a Markdown entry unpacks the
/// bundle first). Another file is `InvalidInput("error.import_entry")`; an
/// HTML entry for an `actor` who may not import HTML is refused
/// (`import.html_not_allowed`). A refused analysis leaves the session as it
/// was.
pub async fn set_entry(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    id: &str,
    entry: &str,
) -> Result<(), ServiceError> {
    let (dir, mut meta) = load_open(parts, actor, id).await?;
    if !meta.candidates.iter().any(|c| c == entry) {
        return Err(ServiceError::InvalidInput("error.import_entry"));
    }
    let kind = entry::kind_of(entry);
    if kind == Kind::Html && !access::can(actor, Perm::ImportHtml) {
        return Err(refused("import.html_not_allowed"));
    }
    meta.kind = Some(kind);
    meta.entry = Some(entry.to_string());
    meta.entry_chosen = true;
    let (tz, now, work_dir) = (parts.site_tz.clone(), jiff::Timestamp::now(), dir.clone());
    let (result, _permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let result = (|| {
            if kind == Kind::Markdown && meta.unpacked.is_none() {
                let upload = meta.upload_path(&work_dir);
                meta.unpacked = Some(entry::unpack_markdown(&upload, &work_dir.join(FILES))?);
            }
            let unpacked = meta.unpacked.as_ref();
            if kind == Kind::Markdown
                && !unpacked.is_some_and(|u| u.files.iter().any(|f| meta.entry.as_ref() == Some(f)))
            {
                return Err(ServiceError::InvalidInput("error.import_entry"));
            }
            let analysis = analyse::analyse(&work_dir, &meta, &tz, now)?;
            Ok::<_, ServiceError>((meta, analysis))
        })();
        (result, permit)
    })
    .await
    .map_err(internal)?;
    let (meta, analysis) = result?;
    finish_analysis(parts, actor, &dir, meta, analysis).await
}

/// Where the web layer writes an "add missing images" upload named `name`
/// for session `id` (a Markdown session): `added.<ext>`. Only images and
/// zips are accepted (`error.import_add_type`); an HTML session is
/// `Conflict("wrong_kind")`.
pub async fn added_upload_path(
    parts: &ImportParts<'_>,
    actor: &User,
    id: &str,
    name: &str,
) -> Result<PathBuf, ServiceError> {
    let (dir, meta) = load_open(parts, actor, id).await?;
    if meta.kind != Some(Kind::Markdown) {
        return Err(ServiceError::Conflict("wrong_kind"));
    }
    let ext = extension(base_name(name));
    if !ADD_EXTENSIONS.contains(&ext.as_str()) {
        return Err(refused("error.import_add_type"));
    }
    Ok(dir.join(format!("added.{ext}")))
}

/// Add images (one image or a zip of images) to a Markdown session: each
/// file whose name equals, ignoring case, the file name of exactly one
/// missing image, or of one file whose check failed (invalid, too large),
/// is placed where that image was looked for (replacing the failed file);
/// the others are listed in `unused_added`. Then analyse again. The upload
/// is removed afterwards; a refused analysis removes the placed images too
/// and puts the replaced files back.
pub async fn add_files(
    parts: &ImportParts<'_>,
    actor: &User,
    permit: SemaphorePermit<'static>,
    id: &str,
    upload: UploadFile,
) -> Result<(), ServiceError> {
    let (dir, meta) = match load_open(parts, actor, id).await {
        Ok(found) => found,
        Err(err) => {
            let path = upload.path.clone();
            // The upload copy is not needed; a leftover goes with the session folder.
            let _ = blocking(move || std::fs::remove_file(path)).await;
            return Err(err);
        }
    };
    let (tz, now, work_dir) = (parts.site_tz.clone(), jiff::Timestamp::now(), dir.clone());
    let (result, _permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        let result = add_files_blocking(&work_dir, meta, &upload, &tz, now);
        // The upload copy is read; a leftover goes with the session folder.
        let _ = std::fs::remove_file(&upload.path);
        (result, permit)
    })
    .await
    .map_err(internal)?;
    let (meta, analysis) = result?;
    finish_analysis(parts, actor, &dir, meta, analysis).await
}

fn add_files_blocking(
    dir: &Path,
    mut meta: Meta,
    upload: &UploadFile,
    tz: &jiff::tz::TimeZone,
    now: jiff::Timestamp,
) -> Result<(Meta, analyse::Analysis), ServiceError> {
    if meta.kind != Some(Kind::Markdown) {
        return Err(ServiceError::Conflict("wrong_kind"));
    }
    let ext = extension(base_name(&upload.name));
    if !ADD_EXTENSIONS.contains(&ext.as_str()) {
        return Err(refused("error.import_add_type"));
    }
    let entry = meta
        .entry
        .clone()
        .ok_or_else(|| anyhow::anyhow!("import session without an entry"))?;
    let mut unpacked = meta
        .unpacked
        .clone()
        .ok_or_else(|| anyhow::anyhow!("Markdown import session not unpacked"))?;
    let prepared = images::prepare(dir, &unpacked.files, &entry, meta.target)?;
    // Lower-case file name → the distinct places missing images were
    // looked for, and the files whose check failed (replaced when added).
    let mut wanted: HashMap<String, Vec<String>> = HashMap::new();
    let mut failed: HashSet<String> = HashSet::new();
    for row in prepared.rows() {
        let target = match (row.outcome, row.resolved, row.found) {
            (Outcome::Missing, Some(resolved), _) => resolved,
            (Outcome::Invalid | Outcome::TooLarge, _, Some(found)) => {
                failed.insert(found.clone());
                found
            }
            _ => continue,
        };
        let name = target.rsplit('/').next().unwrap_or(&target).to_lowercase();
        let places = wanted.entry(name).or_default();
        if !places.contains(&target) {
            places.push(target);
        }
    }
    let files_dir = dir.join(FILES);
    let (mut placed, mut unused) = (Vec::<String>::new(), Vec::new());
    // Failed files moved aside for their replacement: put back on failure.
    let mut aside: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut place = |path: &str, reader: &mut dyn std::io::Read| -> Result<(), ServiceError> {
        let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
        let target = match wanted.get(&name).map(Vec::as_slice) {
            Some([only])
                if entry::is_image_name(path)
                    && !placed.contains(only)
                    && !only.split('/').any(|s| s.contains(['\\', ':', '\0'])) =>
            {
                only.clone()
            }
            _ => {
                unused.push(path.to_string());
                return Ok(());
            }
        };
        let file = files_dir.join(&target);
        if failed.contains(&target) && file.symlink_metadata().is_ok_and(|m| m.is_file()) {
            let backup = dir.join(format!("replaced-{}", aside.len()));
            std::fs::rename(&file, &backup)
                .with_context(|| format!("cannot move {}", file.display()))?;
            aside.push((backup, file.clone()));
        }
        if file.symlink_metadata().is_ok() {
            unused.push(path.to_string());
            return Ok(());
        }
        // A folder of the path that is a file in the upload: nowhere to put it.
        if let Some(parent) = file.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            unused.push(path.to_string());
            return Ok(());
        }
        let mut out = std::fs::File::create_new(&file)
            .with_context(|| format!("cannot write {}", file.display()))?;
        placed.push(target);
        std::io::copy(
            &mut std::io::Read::take(reader, media::IMAGE_MAX + 1),
            &mut out,
        )
        .with_context(|| format!("cannot write {}", file.display()))?;
        Ok(())
    };
    let source = std::fs::File::open(&upload.path)
        .with_context(|| format!("cannot open {}", upload.path.display()))?;
    let result = if ext == "zip" {
        fp_theme::archive::visit_zip(
            std::io::BufReader::new(source),
            &html_posts::HTML_ZIP_LIMITS,
            |path, reader| place(path, reader),
        )
    } else {
        let mut source = source;
        place(base_name(&upload.name), &mut source)
    };
    let remove_placed = |placed: &[String]| {
        for p in placed {
            // Cleanup only: a file already gone, or one left behind, changes no result here.
            let _ = std::fs::remove_file(files_dir.join(p));
        }
        for (backup, file) in &aside {
            // Putting back a file the upload replaced: a failure leaves the
            // session without that file, so it is logged.
            if let Err(err) = std::fs::rename(backup, file) {
                tracing::warn!(%err, file = %file.display(), "import: cannot put a replaced file back");
            }
        }
    };
    if let Err(err) = result {
        remove_placed(&placed);
        return Err(err);
    }
    unused.sort();
    for p in &placed {
        if !unpacked.files.contains(p) {
            unpacked.files.push(p.clone());
        }
    }
    meta.unpacked = Some(unpacked);
    meta.unused_added = unused;
    match analyse::analyse(dir, &meta, tz, now) {
        Ok(analysis) => {
            for (backup, _) in &aside {
                // The import is analysed: the moved-aside copies are no longer needed; a leftover goes with the session.
                let _ = std::fs::remove_file(backup);
            }
            Ok((meta, analysis))
        }
        Err(err) => {
            remove_placed(&placed);
            Err(err)
        }
    }
}
