//! The portfolio's PDF: one file, `pages/cv/<sha256>.pdf`, named by the
//! `portfolio_page` row. The row is the truth: a file the row does not name is
//! an orphan, a row whose file is gone shows as missing.
//!
//! A change writes a temporary file, renames it into place, updates the row
//! and the audit log in one transaction, and only then removes the old
//! file (when the row no longer names it). One lock covers the whole
//! change, so two uploads at once cannot remove each other's file.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::json;
use sha2::{Digest, Sha256};

use super::{Owned, PortfolioParts};
use crate::repo;
use crate::repo::portfolio::PortfolioRow;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access, detached, staging};
use fp_theme::SiteLanguage;

/// Largest accepted PDF, in bytes (10 MB).
pub const PDF_MAX: u64 = 10 * 1024 * 1024;

/// Most characters of the stored file name.
const NAME_MAX: usize = 120;

/// One change of the PDF at a time (see the module docs).
pub(super) static CHANGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The stored PDF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pdf {
    /// Hex SHA-256 of the file, which is also its name on disk.
    pub sha256: String,
    /// The uploaded file's cleaned name.
    pub name: String,
    /// Size in bytes.
    pub size: i64,
    /// UTC stamp of the upload.
    pub uploaded_at: String,
    /// The page changed after the PDF was uploaded or last confirmed.
    pub stale: bool,
    /// The row names a file that is not on disk.
    pub missing: bool,
    /// It came from the About page and was not replaced since.
    pub from_about: bool,
    /// The download button's text set by the owner; `None` for the
    /// default.
    pub label: Option<String>,
}

/// What the admin's tab showed when it sent a PDF form. A form acts only
/// on the state it showed; one from an older tab, or without these fields,
/// is refused with `Conflict("pdf_changed")`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PdfShown {
    /// The PDF's hash; empty for none.
    pub sha256: String,
    /// The content's stored change stamp; empty for none.
    pub content_changed_at: String,
}

/// The download button's text when the owner set none, in the blog's
/// language.
pub fn default_label(language: SiteLanguage) -> &'static str {
    match language {
        SiteLanguage::En => "Download CV (PDF)",
        SiteLanguage::Vi => "Tải CV (PDF)",
    }
}

/// Where the PDF with this hash is stored.
pub fn pdf_path(pages_dir: &Path, sha256: &str) -> PathBuf {
    cv_dir(pages_dir).join(format!("{sha256}.pdf"))
}

fn cv_dir(pages_dir: &Path) -> PathBuf {
    pages_dir.join("cv")
}

fn refused(key: &'static str) -> ServiceError {
    ServiceError::Refused { key, detail: None }
}

fn internal(err: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(anyhow::anyhow!("{err}"))
}

/// The row's PDF, with whether its file is on disk.
pub(super) async fn from_row(pages_dir: &Path, row: &PortfolioRow) -> Option<Pdf> {
    let (sha256, name, size, uploaded_at) = (
        row.pdf_sha256.clone()?,
        row.pdf_name.clone()?,
        row.pdf_size?,
        row.pdf_uploaded_at.clone()?,
    );
    // Stamps are fixed-width UTC strings: text order is time order.
    let stale = match (&row.content_changed_at, &row.pdf_checked_at) {
        (Some(changed), Some(checked)) => changed > checked,
        _ => false,
    };
    let path = pdf_path(pages_dir, &sha256);
    let missing = !tokio::fs::metadata(&path)
        .await
        .map(|m| m.is_file())
        .unwrap_or(false);
    Some(Pdf {
        sha256,
        name,
        size,
        uploaded_at,
        stale,
        missing,
        from_about: row.pdf_from_about,
        label: row.pdf_label.clone(),
    })
}

/// The PDF while its file is on disk, whatever the page's status; `None`
/// otherwise (a missing file is logged). The page and its signed preview
/// show it; [`published_pdf`] is the one to serve.
pub async fn stored_pdf(parts: &PortfolioParts<'_>) -> Result<Option<Pdf>, ServiceError> {
    let row = repo::portfolio::get(&parts.db.read).await?;
    let pdf = from_row(&parts.pages_dir, &row).await;
    if let Some(pdf) = pdf.as_ref().filter(|pdf| pdf.missing) {
        tracing::warn!(sha256 = %pdf.sha256, "the portfolio PDF is missing on disk");
    }
    Ok(pdf.filter(|pdf| !pdf.missing))
}

/// The PDF and its path while the page is published and the file is on
/// disk; `None` otherwise.
pub async fn published_pdf(
    parts: &PortfolioParts<'_>,
) -> Result<Option<(Pdf, PathBuf)>, ServiceError> {
    if !repo::portfolio::is_published(&parts.db.read).await? {
        return Ok(None);
    }
    Ok(stored_pdf(parts).await?.map(|pdf| {
        let path = pdf_path(&parts.pages_dir, &pdf.sha256);
        (pdf, path)
    }))
}

/// A file name for the PDF: no path, no control characters, at most
/// [`NAME_MAX`] characters, always ending `.pdf`; `cv.pdf` when nothing
/// is left.
fn clean_name(name: &str) -> String {
    let plain: String = name.chars().filter(|c| !c.is_control()).collect();
    let base = plain.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let stem = match base.len().checked_sub(4).and_then(|i| base.get(i..)) {
        Some(ext) if ext.eq_ignore_ascii_case(".pdf") => &base[..base.len() - 4],
        _ => base,
    };
    // Dots and spaces in any mix (". .") must not leave a hidden name.
    let stem = stem.trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    let stem: String = stem.chars().take(NAME_MAX - 4).collect();
    let stem = stem.trim_end();
    format!("{}.pdf", if stem.is_empty() { "cv" } else { stem })
}

/// A PDF checked and copied to a temporary file in `pages/cv/`.
struct Staged {
    tmp: PathBuf,
    sha256: String,
    size: u64,
}

/// Check the file at `upload` and copy it to `pages/cv/.tmp-*`, off the
/// async threads. Nothing is left behind when the check fails.
fn stage(pages_dir: &Path, upload: &Path) -> Result<Staged, ServiceError> {
    let mut input = std::fs::File::open(upload).map_err(internal)?;
    if input.metadata().map_err(internal)?.len() > PDF_MAX {
        return Err(refused("error.cv_too_large"));
    }
    let dir = cv_dir(pages_dir);
    std::fs::create_dir_all(&dir).map_err(internal)?;
    let tmp = staging::temp_dir_in(&dir);
    let mut copy = || -> Result<(String, u64), ServiceError> {
        let mut out = std::fs::File::create(&tmp).map_err(internal)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut size = 0u64;
        let mut head = Vec::with_capacity(5);
        loop {
            let n = input.read(&mut buf).map_err(internal)?;
            if n == 0 {
                break;
            }
            if head.len() < 5 {
                head.extend_from_slice(&buf[..n.min(5 - head.len())]);
            }
            size += n as u64;
            if size > PDF_MAX {
                return Err(refused("error.cv_too_large"));
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(internal)?;
        }
        if head != b"%PDF-" {
            return Err(refused("error.cv_type"));
        }
        out.sync_all().map_err(internal)?;
        let hex: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok((hex, size))
    };
    match copy() {
        Ok((sha256, size)) => Ok(Staged { tmp, sha256, size }),
        Err(err) => {
            // Best effort: the refusal is what matters, and a leftover is swept with the orphans.
            let _ = std::fs::remove_file(&tmp);
            Err(err)
        }
    }
}

/// Remove the file of `sha256` unless the row names it now. Failures are
/// logged: a leftover file is an orphan, nothing worse.
pub(super) async fn remove_unnamed(owned: &Owned, sha256: &str) {
    match repo::cleanup::cv_named(&owned.db.read, sha256).await {
        Ok(false) => {
            let path = pdf_path(&owned.pages_dir, sha256);
            if let Err(err) = tokio::fs::remove_file(&path).await
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %path.display(), error = %err, "cannot remove the old portfolio PDF");
            }
        }
        Ok(true) => {}
        Err(err) => tracing::warn!(error = %err, "cannot check the old portfolio PDF"),
    }
}

/// Make the rename of a file into `pages/cv/` durable, as far as the
/// platform allows. Blocking: call it through `spawn_blocking`.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(dir) {
        // Best effort: the rename is done; syncing only makes it durable sooner.
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Store the file at `upload` as the page's PDF under `name` (which is
/// cleaned). Works with a draft page and with no page at all. The old file
/// goes once the row names the new one. Runs to its end even when the
/// caller goes away.
pub async fn set_pdf(
    parts: &PortfolioParts<'_>,
    actor: &User,
    name: &str,
    upload: &Path,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (owned, actor) = (parts.owned(), actor.clone());
    let (name, source) = (clean_name(name), upload.to_path_buf());
    detached(async move {
        let pages_dir = owned.pages_dir.clone();
        let staged = tokio::task::spawn_blocking(move || stage(&pages_dir, &source))
            .await
            .map_err(internal)??;
        let result = store(&owned, &actor, &name, &staged).await;
        if result.is_err() {
            // Best effort: a leftover temporary file is swept with the orphans.
            let _ = tokio::fs::remove_file(&staged.tmp).await;
        }
        result
    })
    .await
}

/// The locked part of [`set_pdf`]. The write connection is taken before
/// the file moves into place, so the orphan tool (which holds it while it
/// checks and deletes) can never see the file without the row.
async fn store(
    owned: &Owned,
    actor: &User,
    name: &str,
    staged: &Staged,
) -> Result<(), ServiceError> {
    let _change = CHANGE.lock().await;
    let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
    let target = pdf_path(&owned.pages_dir, &staged.sha256);
    tokio::fs::rename(&staged.tmp, &target)
        .await
        .map_err(internal)?;
    let dir = cv_dir(&owned.pages_dir);
    // Best effort, like the sync itself: the file is in place either way.
    let _ = tokio::task::spawn_blocking(move || sync_dir(&dir)).await;
    let size = i64::try_from(staged.size).unwrap_or(i64::MAX);
    let written = async {
        let old = repo::portfolio::get(&mut *tx).await?.pdf_sha256;
        repo::portfolio::set_pdf(&mut *tx, &staged.sha256, name, size).await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "portfolio.pdf_uploaded",
            Some("portfolio_page"),
            &json!({ "name": name, "size": size }),
        )
        .await?;
        Ok::<_, anyhow::Error>(old)
    }
    .await;
    let committed = match written {
        Ok(old) => tx.commit().await.map(|()| old).map_err(anyhow::Error::from),
        Err(err) => Err(err),
    };
    let old = match committed {
        Ok(old) => old,
        Err(err) => {
            // The row does not name the new file (unless it already did).
            remove_unnamed(owned, &staged.sha256).await;
            return Err(err.into());
        }
    };
    owned.pages.clear_pages();
    if let Some(old) = old.filter(|old| *old != staged.sha256) {
        remove_unnamed(owned, &old).await;
    }
    Ok(())
}

/// Most characters of the download button's text.
pub const LABEL_MAX: usize = 40;

/// Set the download button's text: trimmed, with runs of spaces made one;
/// empty means the default. More than [`LABEL_MAX`] characters, or a
/// control character, is refused (`error.cv_label_too_long`,
/// `error.cv_label_invalid`). Works with or without a PDF.
pub async fn set_pdf_label(
    parts: &PortfolioParts<'_>,
    actor: &User,
    label: &str,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let label = clean_label(label)?;
    let (owned, actor) = (parts.owned(), actor.clone());
    detached(async move {
        let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
        if repo::portfolio::get(&mut *tx).await?.pdf_label == label {
            return Ok(());
        }
        repo::portfolio::set_pdf_label(&mut *tx, label.as_deref()).await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "portfolio.pdf_label",
            Some("portfolio_page"),
            &json!({ "label": label }),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        owned.pages.clear_pages();
        Ok(())
    })
    .await
}

/// The button text as stored: `None` for an empty one.
fn clean_label(label: &str) -> Result<Option<String>, ServiceError> {
    if label.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return Err(refused("error.cv_label_invalid"));
    }
    let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if label.chars().count() > LABEL_MAX {
        return Err(refused("error.cv_label_too_long"));
    }
    Ok((!label.is_empty()).then_some(label))
}

/// Remove the PDF (row and file), if it is the one `shown`. Nothing to
/// remove is not an error.
pub async fn remove_pdf(
    parts: &PortfolioParts<'_>,
    actor: &User,
    shown: &PdfShown,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (owned, actor, shown) = (parts.owned(), actor.clone(), shown.sha256.clone());
    detached(async move {
        let _change = CHANGE.lock().await;
        let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
        let Some(old) = repo::portfolio::get(&mut *tx).await?.pdf_sha256 else {
            return Ok(());
        };
        if old != shown {
            return Err(ServiceError::Conflict("pdf_changed"));
        }
        repo::portfolio::clear_pdf(&mut *tx).await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "portfolio.pdf_removed",
            Some("portfolio_page"),
            &json!({}),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        owned.pages.clear_pages();
        remove_unnamed(&owned, &old).await;
        Ok(())
    })
    .await
}

/// Say the PDF still matches the page ("the PDF is still right"), if the
/// PDF and the page are as `shown`.
pub async fn confirm_pdf(
    parts: &PortfolioParts<'_>,
    actor: &User,
    shown: &PdfShown,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (owned, actor, shown) = (parts.owned(), actor.clone(), shown.clone());
    detached(async move {
        let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
        let row = repo::portfolio::get(&mut *tx).await?;
        let now = PdfShown {
            sha256: row.pdf_sha256.unwrap_or_default(),
            content_changed_at: row.content_changed_at.unwrap_or_default(),
        };
        // No PDF any more is a change too.
        if now != shown || now.sha256.is_empty() || !repo::portfolio::confirm_pdf(&mut *tx).await? {
            return Err(ServiceError::Conflict("pdf_changed"));
        }
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "portfolio.pdf_confirmed",
            Some("portfolio_page"),
            &json!({}),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        owned.pages.clear_pages();
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_is_trimmed_and_limited() {
        assert_eq!(clean_label("").unwrap(), None);
        assert_eq!(clean_label("  \t ").unwrap(), None);
        assert_eq!(
            clean_label("  Tải   CV\n ").unwrap().as_deref(),
            Some("Tải CV")
        );
        let forty = "ẩ".repeat(LABEL_MAX);
        assert_eq!(clean_label(&forty).unwrap(), Some(forty.clone()));
        assert!(matches!(
            clean_label(&format!("{forty}a")),
            Err(ServiceError::Refused {
                key: "error.cv_label_too_long",
                ..
            })
        ));
        assert!(matches!(
            clean_label("Tải\u{7}CV"),
            Err(ServiceError::Refused {
                key: "error.cv_label_invalid",
                ..
            })
        ));
    }

    #[test]
    fn pdf_names_are_cleaned() {
        assert_eq!(clean_name("../a/CV\r\nX.pdf"), "CVX.pdf");
        assert_eq!(clean_name("C:\\docs\\Hồ sơ.PDF"), "Hồ sơ.pdf");
        assert_eq!(clean_name(""), "cv.pdf");
        assert_eq!(clean_name("  .pdf "), "cv.pdf");
        assert_eq!(clean_name("..."), "cv.pdf");
        assert_eq!(clean_name(". ."), "cv.pdf");
        assert_eq!(clean_name(". .x"), "x.pdf");
        assert_eq!(clean_name(".\u{a0}.\u{3000}x"), "x.pdf");
        assert_eq!(clean_name(&format!(". {}a", " ".repeat(130))), "a.pdf");
        assert_eq!(clean_name(&format!("{}a", " ".repeat(130))), "a.pdf");
        assert_eq!(clean_name(&format!("{}a", ".".repeat(116))), "a.pdf");
        assert_eq!(clean_name("résumé"), "résumé.pdf");
        let long = clean_name(&"a".repeat(200));
        assert_eq!(long.chars().count(), 120);
        assert!(long.ends_with(".pdf"));
        let long = clean_name(&format!("{}.pdf", "é".repeat(200)));
        assert_eq!(long.chars().count(), 120);
        assert!(long.ends_with(".pdf"));
    }

    #[test]
    fn the_path_is_under_cv() {
        assert_eq!(
            pdf_path(Path::new("/d/pages"), "ab"),
            Path::new("/d/pages/cv/ab.pdf")
        );
    }
}
