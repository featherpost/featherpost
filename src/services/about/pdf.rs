//! The About page's PDF: one file, `pages/cv/<sha256>.pdf`, named by the
//! `about_page` row. The row is the truth: a file the row does not name is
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

use super::AboutParts;
use crate::repo;
use crate::repo::about::AboutRow;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access, staging};

/// Largest accepted PDF, in bytes (10 MB).
pub const PDF_MAX: u64 = 10 * 1024 * 1024;

/// Most characters of the stored file name.
const NAME_MAX: usize = 120;

/// One change of the PDF at a time (see the module docs).
static CHANGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The stored PDF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pdf {
    pub sha256: String,
    /// The uploaded file's cleaned name.
    pub name: String,
    pub size: i64,
    pub uploaded_at: String,
    /// The page changed after the PDF was uploaded or last confirmed.
    pub stale: bool,
    /// The row names a file that is not on disk.
    pub missing: bool,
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
pub(super) async fn from_row(parts: &AboutParts<'_>, row: &AboutRow) -> Option<Pdf> {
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
    let path = pdf_path(&parts.pages_dir, &sha256);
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
    })
}

/// The PDF and its path while the page is published and the file is on
/// disk; `None` otherwise (a missing file is logged).
pub async fn published_pdf(parts: &AboutParts<'_>) -> Result<Option<(Pdf, PathBuf)>, ServiceError> {
    if !repo::about::is_published(&parts.db.read).await? {
        return Ok(None);
    }
    let row = repo::about::get(&parts.db.read).await?;
    let Some(pdf) = from_row(parts, &row).await else {
        return Ok(None);
    };
    if pdf.missing {
        tracing::warn!(sha256 = %pdf.sha256, "the About page PDF is missing on disk");
        return Ok(None);
    }
    let path = pdf_path(&parts.pages_dir, &pdf.sha256);
    Ok(Some((pdf, path)))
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
    let stem = stem.trim().trim_start_matches('.');
    let stem: String = if stem.is_empty() {
        "cv".to_string()
    } else {
        stem.chars().take(NAME_MAX - 4).collect()
    };
    format!("{}.pdf", stem.trim_end())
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
            let _ = std::fs::remove_file(&tmp);
            Err(err)
        }
    }
}

/// Remove the file of `sha256` unless the row names it now. Failures are
/// logged: a leftover file is an orphan, nothing worse.
async fn remove_unnamed(parts: &AboutParts<'_>, sha256: &str) {
    match repo::cleanup::cv_named(&parts.db.read, sha256).await {
        Ok(false) => {
            let path = pdf_path(&parts.pages_dir, sha256);
            if let Err(err) = tokio::fs::remove_file(&path).await
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %path.display(), error = %err, "cannot remove the old About page PDF");
            }
        }
        Ok(true) => {}
        Err(err) => tracing::warn!(error = %err, "cannot check the old About page PDF"),
    }
}

/// Store the file at `upload` as the page's PDF under `name` (which is
/// cleaned). Works with a draft page and with no page at all. The old file
/// goes once the row names the new one.
pub async fn set_pdf(
    parts: &AboutParts<'_>,
    actor: &User,
    name: &str,
    upload: &Path,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let name = clean_name(name);
    let (pages_dir, source) = (parts.pages_dir.clone(), upload.to_path_buf());
    let staged = tokio::task::spawn_blocking(move || stage(&pages_dir, &source))
        .await
        .map_err(internal)??;

    let _change = CHANGE.lock().await;
    let target = pdf_path(&parts.pages_dir, &staged.sha256);
    if let Err(err) = tokio::fs::rename(&staged.tmp, &target).await {
        let _ = tokio::fs::remove_file(&staged.tmp).await;
        return Err(internal(err));
    }
    let size = i64::try_from(staged.size).unwrap_or(i64::MAX);
    let committed = async {
        let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
        let old = repo::about::get(&mut *tx).await?.pdf_sha256;
        repo::about::set_pdf(&mut *tx, &staged.sha256, &name, size).await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "about.pdf_uploaded",
            Some("about_page"),
            &json!({ "name": name, "size": size }),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        Ok::<_, ServiceError>(old)
    }
    .await;
    let old = match committed {
        Ok(old) => old,
        Err(err) => {
            // The row does not name the new file: drop it unless it is the
            // one the row still names.
            remove_unnamed(parts, &staged.sha256).await;
            return Err(err);
        }
    };
    parts.pages.clear_pages();
    if let Some(old) = old.filter(|old| *old != staged.sha256) {
        remove_unnamed(parts, &old).await;
    }
    Ok(())
}

/// Remove the PDF (row and file). Nothing to remove is not an error.
pub async fn remove_pdf(parts: &AboutParts<'_>, actor: &User) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let _change = CHANGE.lock().await;
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let Some(old) = repo::about::get(&mut *tx).await?.pdf_sha256 else {
        return Ok(());
    };
    repo::about::clear_pdf(&mut *tx).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "about.pdf_removed",
        Some("about_page"),
        &json!({}),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    remove_unnamed(parts, &old).await;
    Ok(())
}

/// Say the PDF still matches the page ("the PDF is still right").
pub async fn confirm_pdf(parts: &AboutParts<'_>, actor: &User) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    if !repo::about::confirm_pdf(&mut *tx).await? {
        return Err(ServiceError::NotFound);
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "about.pdf_confirmed",
        Some("about_page"),
        &json!({}),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_names_are_cleaned() {
        assert_eq!(clean_name("../a/CV\r\nX.pdf"), "CVX.pdf");
        assert_eq!(clean_name("C:\\docs\\Hồ sơ.PDF"), "Hồ sơ.pdf");
        assert_eq!(clean_name(""), "cv.pdf");
        assert_eq!(clean_name("  .pdf "), "cv.pdf");
        assert_eq!(clean_name("..."), "cv.pdf");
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
