//! The installed themes the admin can choose, and their screenshots.

use bytes::Bytes;

use fp_theme::BUILTIN_NAME;

use super::keys::{Key, parse_key, version_order};
use super::{ThemeParts, active_key, internal};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::users::User;

/// The screenshot of the installed theme `key` (`assets/screenshot.png`)
/// and the hash of the upload it came from (of the file itself for the
/// built-in theme), or `None` when the theme is not installed or has none.
pub async fn screenshot(
    parts: &ThemeParts<'_>,
    key: &str,
) -> Result<Option<(Bytes, String)>, ServiceError> {
    let (name, version) = match parse_key(key) {
        None => return Ok(None),
        Some(Key::Builtin) => {
            return Ok(parts
                .builtin
                .screenshot()
                .map(|a| (a.bytes.clone(), a.hash8.clone())));
        }
        Some(Key::Uploaded { name, version }) => (name, version),
    };
    let Some(row) = repo::themes::find(&parts.db.read, name, version).await? else {
        return Ok(None);
    };
    let path = parts
        .version_dir(name, version)
        .join("assets/screenshot.png");
    match tokio::fs::read(&path).await {
        Ok(bytes) => Ok(Some((Bytes::from(bytes), row.sha256))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(internal(format!("cannot read {}: {err}", path.display()))),
    }
}

/// Whether the installed version `key` ships a screenshot (checked on disk
/// for uploaded versions, which are not loaded unless active).
pub async fn has_screenshot(parts: &ThemeParts<'_>, key: &str) -> bool {
    match parse_key(key) {
        None => false,
        Some(Key::Builtin) => parts.builtin.has_screenshot(),
        Some(Key::Uploaded { name, version }) => {
            let path = parts
                .version_dir(name, version)
                .join("assets/screenshot.png");
            tokio::fs::metadata(path).await.is_ok_and(|m| m.is_file())
        }
    }
}

/// A theme the admin can choose: the built-in one or an uploaded version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledTheme {
    /// `default` for the built-in theme, else `name@version`.
    pub key: String,
    pub name: String,
    pub version: String,
    pub builtin: bool,
    /// Whether the `active_theme` setting names it. After a startup
    /// fallback the site serves the built-in theme while this stays set.
    pub active: bool,
    /// Unpacked size of the installed files (0 for the built-in theme).
    pub size_bytes: u64,
    /// Number of installed files (0 for the built-in theme).
    pub file_count: u64,
    /// When it was installed (`None` for the built-in theme).
    pub installed_at: Option<String>,
    /// SHA-256 of the uploaded zip, hex (empty for the built-in theme).
    pub sha256: String,
    /// The upload's warnings ([`fp_theme::report::upload_warnings`]); set
    /// by [`install`](super::install) only, empty in the list.
    pub warnings: Vec<&'static str>,
}

/// Every theme the admin can choose: the built-in one first, then the
/// uploaded versions by name, newest version first.
pub async fn list(parts: &ThemeParts<'_>) -> Result<Vec<InstalledTheme>, ServiceError> {
    let active = active_key(&parts.db.read).await?;
    let mut rows = repo::themes::all(&parts.db.read).await?;
    rows.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| version_order(&b.version).cmp(&version_order(&a.version)))
    });
    let builtin = parts.builtin;
    let mut themes = vec![InstalledTheme {
        key: BUILTIN_NAME.to_string(),
        name: builtin.name().to_string(),
        version: builtin.version().to_string(),
        builtin: true,
        active: active == BUILTIN_NAME,
        size_bytes: 0,
        file_count: 0,
        installed_at: None,
        sha256: String::new(),
        warnings: Vec::new(),
    }];
    themes.extend(rows.into_iter().map(|row| {
        let key = format!("{}@{}", row.name, row.version);
        InstalledTheme {
            active: key == active,
            key,
            name: row.name,
            version: row.version,
            builtin: false,
            size_bytes: u64::try_from(row.size_bytes).unwrap_or(0),
            file_count: u64::try_from(row.file_count).unwrap_or(0),
            installed_at: Some(row.installed_at),
            sha256: row.sha256,
            warnings: Vec::new(),
        }
    }));
    Ok(themes)
}

/// `Ok` when `actor` may get a signed preview link of the theme `key`: an
/// administrator, and `key` installed. The link itself is then the
/// permission (it is checked again only for being installed and loading).
pub async fn check_previewable(
    parts: &ThemeParts<'_>,
    actor: &User,
    key: &str,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    if list(parts).await?.iter().any(|t| t.key == key) {
        Ok(())
    } else {
        Err(ServiceError::NotFound)
    }
}
