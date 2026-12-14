//! What to check: a theme folder or a zip, by the path the user named.

use std::fs;
use std::path::{Path, PathBuf};

/// What to check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A theme folder: walked, packed in memory, then checked as that zip.
    Folder(PathBuf),
    /// A theme zip, checked as uploaded.
    Zip(PathBuf),
}

/// The input cannot be checked at all (a usage or I/O problem, not a
/// verdict on the theme).
#[derive(Debug, thiserror::Error)]
pub enum InputError {
    /// Nothing at this path.
    #[error("{0}: no such file or folder")]
    Missing(String),
    /// Neither a folder nor a file ending in `.zip`.
    #[error("{0}: not a .zip file or a folder")]
    NotZipOrFolder(String),
    /// It exists but could not be read; the message names the path.
    #[error("{0}")]
    Unreadable(String),
}

impl Input {
    /// A folder, or a file whose extension is `zip` (any case).
    pub fn from_path(path: &Path) -> Result<Input, InputError> {
        let shown = path.display().to_string();
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(InputError::Missing(shown));
            }
            Err(err) => {
                return Err(InputError::Unreadable(format!(
                    "cannot read {shown}: {err}"
                )));
            }
        };
        let zip = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        if meta.is_dir() {
            Ok(Input::Folder(path.to_path_buf()))
        } else if meta.is_file() && zip {
            Ok(Input::Zip(path.to_path_buf()))
        } else {
            Err(InputError::NotZipOrFolder(shown))
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Input::Folder(_) => "folder",
            Input::Zip(_) => "zip",
        }
    }
}
