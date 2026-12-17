//! A file upload kept on disk only while its handler works on it: streamed
//! to `tmp/upload/`, then read by the service that checks and stores it.

use std::path::PathBuf;

use crate::app::AppState;
use crate::error::AppError;
use crate::web::upload::UploadKind;
use crate::web::upload_file::{CsrfUploadToFile, Saved};

/// An upload streamed to `tmp/upload/`, removed once handled.
pub(crate) struct TempUpload {
    /// The file name the browser sent.
    pub name: String,
    pub path: PathBuf,
}

impl Drop for TempUpload {
    fn drop(&mut self) {
        // Stored or refused by now: the copy is not needed. A file left by
        // a failed removal goes at the next start-up.
        if let Err(err) = std::fs::remove_file(&self.path) {
            tracing::warn!(%err, path = %self.path.display(), "cannot remove an upload");
        }
    }
}

/// Stream the upload to a new file under `tmp/upload/`, named after
/// `prefix`, so it is never held in memory: the file, or the catalog key of
/// the refusal (none, empty, cut short, too large, a second file).
pub(crate) async fn save_upload<K: UploadKind>(
    state: &AppState,
    prefix: &str,
    upload: &mut CsrfUploadToFile<K>,
) -> Result<Result<TempUpload, &'static str>, AppError> {
    let dir = state.cfg.upload_tmp_dir();
    let saved = upload
        .save(async |_name: &str| -> Result<_, std::io::Error> {
            tokio::fs::create_dir_all(&dir).await?;
            let name = format!("{prefix}-{}", crate::security::tokens::random_hex());
            Ok((dir.join(name), ()))
        })
        .await;
    match saved {
        Saved::Done { file, .. } => Ok(Ok(TempUpload {
            name: file.name,
            path: file.path,
        })),
        Saved::Refused { key } | Saved::Failed { key, .. } => Ok(Err(key)),
        Saved::Rejected(error) | Saved::Broken { error, .. } => {
            Err(AppError::Internal(anyhow::Error::from(error)))
        }
    }
}
