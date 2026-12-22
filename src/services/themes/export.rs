//! Downloading an installed theme as a zip, to change it or install it on
//! another blog.

use bytes::Bytes;

use fp_theme::folder;
use fp_theme::pack::pack_bytes;

use super::keys::{Key, parse_key};
use super::{ThemeParts, internal};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::users::User;

/// The name a downloaded built-in theme gets: an upload may not be named
/// `default`, so the copy is installable as it is.
pub const BUILTIN_COPY_NAME: &str = "default-copy";

/// A theme zip: the file name to save it as and its bytes.
#[derive(Debug)]
pub struct ThemeZip {
    /// `<name>-<version>.zip`.
    pub file_name: String,
    pub bytes: Vec<u8>,
}

/// The installed theme `key` as a zip in the layout `fpost-theme pack`
/// writes (files only, sorted, fixed dates), so the same files give the
/// same bytes. The built-in theme comes renamed to [`BUILTIN_COPY_NAME`].
/// Nothing is written or logged: downloading changes nothing.
pub async fn export(
    parts: &ThemeParts<'_>,
    actor: &User,
    key: &str,
) -> Result<ThemeZip, ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    match parse_key(key).ok_or(ServiceError::NotFound)? {
        Key::Builtin => {
            let version = parts.builtin.version().to_string();
            let files = renamed_builtin()?;
            let bytes = tokio::task::spawn_blocking(move || pack_bytes(&files))
                .await
                .map_err(internal)?;
            Ok(ThemeZip {
                file_name: format!("{BUILTIN_COPY_NAME}-{version}.zip"),
                bytes,
            })
        }
        Key::Uploaded { name, version } => {
            if repo::themes::find(&parts.db.read, name, version)
                .await?
                .is_none()
            {
                return Err(ServiceError::NotFound);
            }
            let dir = parts.version_dir(name, version);
            let bytes = tokio::task::spawn_blocking(move || {
                folder::walk(&dir).map(|walked| pack_bytes(&walked.files))
            })
            .await
            .map_err(internal)?
            .map_err(internal)?;
            Ok(ThemeZip {
                file_name: format!("{name}-{version}.zip"),
                bytes,
            })
        }
    }
}

/// The built-in theme's files with `name = "default"` in `theme.toml`
/// replaced by [`BUILTIN_COPY_NAME`].
fn renamed_builtin() -> Result<Vec<(String, Bytes)>, ServiceError> {
    let from = format!("name = \"{}\"", fp_theme::BUILTIN_NAME);
    let to = format!("name = \"{BUILTIN_COPY_NAME}\"");
    fp_theme::builtin_entries()
        .into_iter()
        .map(|(path, bytes)| {
            if path != "theme.toml" {
                return Ok((path, bytes));
            }
            let text = std::str::from_utf8(&bytes).map_err(internal)?;
            if !text.contains(&from) {
                return Err(internal("the built-in theme.toml has no name line"));
            }
            Ok((path, Bytes::from(text.replacen(&from, &to, 1))))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builtin_copy_is_renamed_and_still_a_theme() {
        let files = renamed_builtin().unwrap();
        let manifest = files.iter().find(|(p, _)| p == "theme.toml").unwrap();
        let text = std::str::from_utf8(&manifest.1).unwrap();
        assert!(text.starts_with("name = \"default-copy\""), "{text}");
        assert!(fp_theme::valid_name(BUILTIN_COPY_NAME));
        let zip = pack_bytes(&files);
        let checked = fp_theme::check::check_zip(&zip).unwrap();
        assert_eq!(checked.theme.name(), BUILTIN_COPY_NAME);
        // A copy to start from: picture, licence and readme included, so
        // the upload shows no "missing" warning for them.
        for path in ["assets/screenshot.png", "LICENSE", "README.md"] {
            assert!(files.iter().any(|(p, _)| p == path), "{path}");
        }
    }
}
