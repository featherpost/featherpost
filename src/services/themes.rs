//! Installed themes: upload from a zip, list, activate, delete, saved
//! options, and the active theme at startup.
//!
//! Uploaded versions live side by side in `DATA_DIR/themes/<name>/<version>/`
//! with one `themes` row each; the built-in theme has neither. The
//! `active_theme` setting names the live theme (`default` or
//! `name@version`); `theme_options.<name>` holds the saved options of a
//! theme name, shared by all its versions.

use crate::security::permissions::Perm;
use crate::services::access;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use serde_json::json;
use sqlx::SqliteExecutor;
use tokio::sync::SemaphorePermit;

use fp_theme::check::{CheckedZip, ZipCheckError, check_zip};
use fp_theme::{BUILTIN_NAME, Theme, ThemeLoadError, valid_name, valid_version};

use crate::db::Db;
use crate::repo;
use crate::services::notifications::{self, Channels, Severity};
use crate::services::users::User;
use crate::services::{ClearPages, ServiceError, archive_key, staging};

/// Largest theme zip accepted, in bytes (20 MiB); `web::extract` and the
/// admin read it here.
pub use fp_theme::check::THEME_ZIP_MAX;

/// The setting naming the active theme.
const ACTIVE_SETTING: &str = "active_theme";

/// The setting holding the saved options of the theme named `name`.
pub fn options_setting(name: &str) -> String {
    format!("theme_options.{name}")
}

/// The parts of the application state the theme services work on (see
/// `AppState::theme_parts`).
pub struct ThemeParts<'a> {
    pub db: &'a Db,
    /// `DATA_DIR/themes`.
    pub themes_dir: PathBuf,
    /// The active theme, swapped on activation.
    pub active: &'a RwLock<Arc<Theme>>,
    /// The built-in theme, always loaded.
    pub builtin: &'a Arc<Theme>,
    /// The one theme kept loaded for previews, if any.
    pub preview: &'a RwLock<Option<Arc<Theme>>>,
    /// When a theme was last activated (unix seconds; 0: not since start).
    pub switched_at: &'a AtomicI64,
    pub pages: &'a dyn ClearPages,
}

impl ThemeParts<'_> {
    /// The active theme.
    pub fn active(&self) -> Arc<Theme> {
        // The slot holds a plain Arc; a poisoned lock still holds a usable value.
        self.active
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Make `theme` the active theme for every following request.
    pub fn set_active(&self, theme: Arc<Theme>) {
        *self.active.write().unwrap_or_else(|p| p.into_inner()) = theme;
    }

    /// The theme kept loaded for previews, if any.
    pub fn preview(&self) -> Option<Arc<Theme>> {
        self.preview
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Keep `theme` (or nothing) as the preview theme.
    pub fn set_preview(&self, theme: Option<Arc<Theme>>) {
        *self.preview.write().unwrap_or_else(|p| p.into_inner()) = theme;
    }

    /// The folder of an installed version.
    fn version_dir(&self, name: &str, version: &str) -> PathBuf {
        self.themes_dir.join(name).join(version)
    }
}

/// Whether `key` could name an installed theme (`default` or a valid
/// `name@version`). Says nothing about whether it is installed.
pub fn is_key(key: &str) -> bool {
    parse_key(key).is_some()
}

/// Compare two `MAJOR.MINOR.PATCH` versions by number.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    version_order(a).cmp(&version_order(b))
}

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
    /// by [`install`] only, empty in the list.
    pub warnings: Vec<&'static str>,
}

/// A theme operation refused with the catalog `key` and its `{detail}`.
fn refused(key: &'static str, detail: Option<String>) -> ServiceError {
    ServiceError::Refused { key, detail }
}

/// The admin catalog key of a code from `Theme::validate_options`: the
/// library reports codes without the `error.` prefix.
fn option_key(code: &str) -> &'static str {
    match code {
        "theme_option_color" => "error.theme_option_color",
        "theme_option_choice" => "error.theme_option_choice",
        "theme_option_text" => "error.theme_option_text",
        // The library has no other code; a refusal still reads sensibly.
        _ => "error.theme_invalid",
    }
}

/// A theme that fails its checks, with the file and reason as the detail.
fn invalid(err: &ThemeLoadError) -> ServiceError {
    refused("error.theme_invalid", Some(err.to_string()))
}

/// What a theme key names.
#[derive(Debug, PartialEq, Eq)]
enum Key<'a> {
    Builtin,
    Uploaded { name: &'a str, version: &'a str },
}

/// Parse `default` or `name@version`; anything else (including names that
/// could not have been installed) is `None`. A parsed key is safe to use
/// as path segments.
fn parse_key(key: &str) -> Option<Key<'_>> {
    if key == BUILTIN_NAME {
        return Some(Key::Builtin);
    }
    let (name, version) = key.split_once('@')?;
    (valid_name(name) && name != BUILTIN_NAME && valid_version(version))
        .then_some(Key::Uploaded { name, version })
}

/// Sort key of a version: each part by its numeric value (digits only, any
/// length), so `1.10.0` sorts after `1.9.3`.
fn version_order(version: &str) -> Vec<(usize, &str)> {
    version
        .split('.')
        .map(|part| {
            let digits = part.trim_start_matches('0');
            (digits.len(), digits)
        })
        .collect()
}

/// The key the `active_theme` setting holds (`default` when unset).
async fn active_key(db: impl SqliteExecutor<'_>) -> Result<String, ServiceError> {
    let key: Option<String> = repo::settings::get(db, ACTIVE_SETTING).await?;
    Ok(key.unwrap_or_else(|| BUILTIN_NAME.to_string()))
}

fn internal(err: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(anyhow::anyhow!("{err}"))
}

/// Load an installed version from disk and run every check, sample
/// renders included (the files may have changed since the upload).
async fn load_installed(dir: PathBuf, name: &str, version: &str) -> Result<Theme, ThemeLoadError> {
    let (name, version) = (name.to_string(), version.to_string());
    tokio::task::spawn_blocking(move || {
        let theme = Theme::load_dir(&dir)?;
        if theme.name() != name || theme.version() != version {
            return Err(ThemeLoadError::at(
                "theme.toml",
                format!(
                    "names {} {}, but the theme is installed as {name} {version}",
                    theme.name(),
                    theme.version()
                ),
            ));
        }
        theme.check_samples()?;
        Ok(theme)
    })
    .await
    .unwrap_or_else(|err| Err(ThemeLoadError::new(format!("loading stopped: {err}"))))
}

/// An upload that passed every check, its files written to a temporary
/// folder next to where they will live.
struct Staged {
    name: String,
    version: String,
    tmp: PathBuf,
    size_bytes: u64,
    file_count: u64,
    sha256: String,
}

/// A checked zip refused with exactly the key and detail an upload gets:
/// the library's codes mapped to the admin catalog keys.
fn zip_refused(err: ZipCheckError) -> ServiceError {
    match err {
        ZipCheckError::TooLarge => refused("error.theme_too_large", None),
        ZipCheckError::Archive(err) => refused(archive_key(&err), err.path().map(str::to_string)),
        ZipCheckError::Theme(err) => invalid(&err),
    }
}

/// Write the files of `checked` to `themes/.tmp-<random>/` (directly in
/// `themes/`, where the maintenance sweep finds a leftover). On failure the
/// temporary folder is removed.
fn write_staged(themes_dir: &Path, checked: CheckedZip) -> anyhow::Result<Staged> {
    let tmp = staging::temp_dir_in(themes_dir);
    let size_bytes = staging::write_files(
        &tmp,
        checked
            .files
            .iter()
            .map(|(path, bytes)| (path.as_str(), &bytes[..])),
    )?;
    Ok(Staged {
        name: checked.theme.name().to_string(),
        version: checked.theme.version().to_string(),
        tmp,
        size_bytes,
        file_count: checked.files.len() as u64,
        sha256: checked.sha256,
    })
}

/// Install a theme from an uploaded zip. Nothing is installed unless every
/// check passes: the zip is safe, the theme loads, every template renders
/// with the samples, and that name and version is not installed yet.
///
/// The files are written to a temporary folder, then the row is inserted
/// and the folder renamed to `<version>/` inside one transaction. The
/// write pool has one connection, so two uploads of the same version are
/// serialised there: the second insert finds the row and is refused.
///
/// `permit` is the heavy upload slot ([`staging::upload_permit`]): it
/// moves into each blocking step (unpack and check, write) and comes back
/// with its result, so it stays taken until that work ends even when the
/// caller's future is dropped, and is held until the install is done.
pub async fn install(
    parts: &ThemeParts<'_>,
    actor: &User,
    zip: &[u8],
    permit: SemaphorePermit<'static>,
) -> Result<InstalledTheme, ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let zip = Bytes::copy_from_slice(zip);
    let (checked, permit) = tokio::task::spawn_blocking(move || {
        staging::blocking_hook();
        // Unpacking (up to 50 MiB in memory) and the sample renders take
        // the image work slot, so they never add to an image decode's peak.
        let checked = staging::image_work_permit_blocking().map(|_work| check_zip(&zip));
        (checked, permit)
    })
    .await
    .map_err(internal)?;
    let checked = checked?.map_err(zip_refused)?;
    let warnings = fp_theme::report::upload_warnings(&checked);
    let (name, version) = (checked.theme.name(), checked.theme.version());
    if repo::themes::find(&parts.db.read, name, version)
        .await?
        .is_some()
    {
        return Err(refused(
            "error.theme_exists",
            Some(format!("{name} {version}")),
        ));
    }

    let themes_dir = parts.themes_dir.clone();
    let (staged, _permit) =
        tokio::task::spawn_blocking(move || (write_staged(&themes_dir, checked), permit))
            .await
            .map_err(internal)?;
    let staged = staged?;
    let result = commit_install(parts, actor, &staged).await;
    if result.is_err() {
        staging::remove_dir(&staged.tmp);
    }
    result.map(|theme| InstalledTheme { warnings, ..theme })
}

/// Record the staged version and move its files into place.
async fn commit_install(
    parts: &ThemeParts<'_>,
    actor: &User,
    staged: &Staged,
) -> Result<InstalledTheme, ServiceError> {
    let (name, version) = (staged.name.as_str(), staged.version.as_str());
    let key = format!("{name}@{version}");
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let inserted = repo::themes::insert(
        &mut *tx,
        &repo::themes::NewTheme {
            name,
            version,
            size_bytes: i64::try_from(staged.size_bytes).unwrap_or(i64::MAX),
            file_count: i64::try_from(staged.file_count).unwrap_or(i64::MAX),
            sha256: &staged.sha256,
            installed_by: Some(actor.id),
        },
    )
    .await?;
    if !inserted {
        return Err(refused(
            "error.theme_exists",
            Some(format!("{name} {version}")),
        ));
    }
    let target = parts.version_dir(name, version);
    // The row did not exist, so a folder already there is left over from an
    // interrupted install or delete: it is replaced.
    staging::move_into_place(&staged.tmp, &target)?;
    let finish = async {
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "theme.install",
            Some(&format!("theme:{key}")),
            &json!({
                "name": name,
                "version": version,
                "size": staged.size_bytes,
                "files": staged.file_count,
                "sha256": staged.sha256,
            }),
        )
        .await?;
        notifications::raise(
            &mut tx,
            "theme.installed",
            Severity::Info,
            &json!({ "name": name, "version": version }),
            None,
            false,
            &Channels::default(),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        Ok::<_, ServiceError>(())
    };
    if let Err(err) = finish.await {
        staging::remove_dir(&target);
        return Err(err);
    }
    let installed_at = repo::themes::find(&parts.db.read, name, version)
        .await?
        .map(|row| row.installed_at);
    Ok(InstalledTheme {
        key,
        name: name.to_string(),
        version: version.to_string(),
        builtin: false,
        active: false,
        size_bytes: staged.size_bytes,
        file_count: staged.file_count,
        installed_at,
        sha256: staged.sha256.clone(),
        warnings: Vec::new(),
    })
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

/// Make the theme `key` the live one: it is loaded and checked again, the
/// setting is stored, the theme swapped and the page cache cleared.
/// Unknown keys are `NotFound`; a version that no longer loads is refused
/// with the reason.
pub async fn activate(parts: &ThemeParts<'_>, actor: &User, key: &str) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let parsed = parse_key(key).ok_or(ServiceError::NotFound)?;
    let theme = match parsed {
        Key::Builtin => parts.builtin.clone(),
        Key::Uploaded { name, version } => {
            if repo::themes::find(&parts.db.read, name, version)
                .await?
                .is_none()
            {
                return Err(ServiceError::NotFound);
            }
            let dir = parts.version_dir(name, version);
            let theme = load_installed(dir, name, version)
                .await
                .map_err(|err| invalid(&err))?;
            Arc::new(theme)
        }
    };

    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    if let Key::Uploaded { name, version } = parsed
        && repo::themes::find(&mut *tx, name, version).await?.is_none()
    {
        // Deleted while it was loading.
        return Err(ServiceError::NotFound);
    }
    let previous = active_key(&mut *tx).await?;
    repo::settings::set(&mut *tx, ACTIVE_SETTING, key).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "theme.activate",
        Some(&format!("theme:{key}")),
        &json!({ "previous": previous }),
    )
    .await?;
    // Swapped while the transaction holds the only write connection, so
    // concurrent activations swap in the order they commit.
    let served = parts.active();
    parts.set_active(theme);
    if let Err(err) = tx.commit().await {
        parts.set_active(served);
        return Err(anyhow::Error::from(err).into());
    }
    parts.pages.clear_pages();
    // A preview started before this activation ends (the public layer
    // clears its cookie), so the admin sees the theme just activated.
    parts
        .switched_at
        .store(jiff::Timestamp::now().as_second(), Ordering::Relaxed);
    Ok(())
}

/// Delete an uploaded version that is not active: its row, its files, and
/// the saved options of its name when no version of that name remains.
pub async fn delete(parts: &ThemeParts<'_>, actor: &User, key: &str) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let (name, version) = match parse_key(key).ok_or(ServiceError::NotFound)? {
        Key::Builtin => return Err(refused("error.theme_builtin", None)),
        Key::Uploaded { name, version } => (name, version),
    };
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    if active_key(&mut *tx).await? == key || parts.active().key() == key {
        return Err(refused("error.theme_in_use", None));
    }
    if !repo::themes::delete(&mut *tx, name, version).await? {
        return Err(ServiceError::NotFound);
    }
    let last = repo::themes::count_versions(&mut *tx, name).await? == 0;
    if last {
        repo::settings::delete(&mut *tx, &options_setting(name)).await?;
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "theme.delete",
        Some(&format!("theme:{key}")),
        &json!({ "name": name, "version": version }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;

    if parts.preview().is_some_and(|t| t.key() == key) {
        parts.set_preview(None);
    }
    // The row goes first: a folder left by a failure here is replaced by
    // the next install of this version.
    staging::remove_dir(&parts.version_dir(name, version));
    if last {
        // Only when empty; a concurrent upload's temporary folder keeps it.
        let _ = std::fs::remove_dir(parts.themes_dir.clone().join(name));
    }
    Ok(())
}

/// Check and save the options form of the active theme, under its name
/// (shared by its versions), then clear the page cache. A refused value is
/// `ServiceError::Theme` with the option key as the detail.
pub async fn save_options(
    parts: &ThemeParts<'_>,
    actor: &User,
    form: &[(String, String)],
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let theme = parts.active();
    let values = theme
        .validate_options(form)
        .map_err(|(option, code)| refused(option_key(code), Some(option)))?;
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::settings::set(&mut *tx, &options_setting(theme.name()), &values).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "theme.options",
        Some(&format!("theme:{}", theme.key())),
        &json!({ "name": theme.name(), "values": values }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    Ok(())
}

/// The saved options of the theme named `name` (`null` when none).
pub async fn saved_options(
    db: impl SqliteExecutor<'_>,
    name: &str,
) -> Result<serde_json::Value, ServiceError> {
    let saved: Option<serde_json::Value> = repo::settings::get(db, &options_setting(name)).await?;
    Ok(saved.unwrap_or(serde_json::Value::Null))
}

/// The theme a preview of `key` renders with, or `None` when `key` names
/// no installed theme or the version no longer loads (logged). The
/// built-in theme is always loaded; an installed version is taken from the
/// preview slot when it holds that version, else loaded, checked and put
/// in the slot in place of the previous one. No lock is held while loading.
pub async fn load_preview(
    parts: &ThemeParts<'_>,
    key: &str,
) -> Result<Option<Arc<Theme>>, ServiceError> {
    let (name, version) = match parse_key(key) {
        None => return Ok(None),
        Some(Key::Builtin) => return Ok(Some(parts.builtin.clone())),
        Some(Key::Uploaded { name, version }) => (name, version),
    };
    // Checked on every request, even with the slot filled: a version
    // deleted while it was loading may have reached the slot after delete
    // emptied it.
    if repo::themes::find(&parts.db.read, name, version)
        .await?
        .is_none()
    {
        return Ok(None);
    }
    if let Some(theme) = parts.preview().filter(|t| t.key() == key) {
        return Ok(Some(theme));
    }
    match load_installed(parts.version_dir(name, version), name, version).await {
        Ok(theme) => {
            let theme = Arc::new(theme);
            parts.set_preview(Some(theme.clone()));
            Ok(Some(theme))
        }
        Err(err) => {
            tracing::warn!(
                theme = %key,
                path = err.path.as_deref().unwrap_or(""),
                error = %err,
                "the preview theme failed to load"
            );
            Ok(None)
        }
    }
}

/// The theme to serve at startup: the one the `active_theme` setting names.
/// When it cannot be loaded or fails its checks, the error (theme key, file
/// and reason) is logged and the built-in theme is served; the setting is
/// kept so that fixing the files and restarting brings the theme back.
pub async fn load_active(parts: &ThemeParts<'_>) -> Result<Arc<Theme>, ServiceError> {
    let key = active_key(&parts.db.read).await?;
    let builtin = parts.builtin.clone();
    match parse_key(&key) {
        Some(Key::Builtin) => Ok(builtin),
        None => {
            tracing::error!(theme = %key, "the active_theme setting names no theme; serving the built-in theme");
            Ok(builtin)
        }
        Some(Key::Uploaded { name, version }) => {
            match load_installed(parts.version_dir(name, version), name, version).await {
                Ok(theme) => {
                    tracing::info!(theme = %key, "active theme loaded");
                    Ok(Arc::new(theme))
                }
                Err(err) => {
                    tracing::error!(
                        theme = %key,
                        path = err.path.as_deref().unwrap_or(""),
                        error = %err,
                        "the active theme failed to load; serving the built-in theme"
                    );
                    Ok(builtin)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_codes_map_to_their_old_keys() {
        for code in [
            "theme_option_color",
            "theme_option_choice",
            "theme_option_text",
        ] {
            assert_eq!(option_key(code), format!("error.{code}"));
        }
    }

    #[test]
    fn keys() {
        assert_eq!(parse_key("default"), Some(Key::Builtin));
        assert_eq!(
            parse_key("paper@1.10.0"),
            Some(Key::Uploaded {
                name: "paper",
                version: "1.10.0"
            })
        );
        for bad in [
            "",
            "paper",
            "paper@",
            "@1.0.0",
            "default@1.0.0",
            "Paper@1.0.0",
            "../x@1.0.0",
            "paper@1.0",
            "paper@1.0.0/..",
            "paper@1.0.0@1.0.0",
        ] {
            assert_eq!(parse_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_error_key_has_a_message() {
        use crate::render::i18n::{Locale, translate};
        let keys = [
            "error.zip_not_zip",
            "error.zip_too_many",
            "error.zip_too_large",
            "error.zip_ratio",
            "error.zip_unsafe_path",
            "error.zip_link",
            "error.zip_duplicate",
            "error.zip_file_folder",
            "error.theme_too_large",
            "error.theme_invalid",
            "error.theme_exists",
            "error.theme_in_use",
            "error.theme_builtin",
            "error.theme_option_color",
            "error.theme_option_choice",
            "error.theme_option_text",
        ];
        for key in keys {
            for locale in [Locale::En, Locale::Vi] {
                assert!(translate(locale, key).is_some(), "{key} {locale:?}");
            }
        }
    }

    #[test]
    fn versions_compare_by_number() {
        let mut v = vec!["1.2.0", "1.10.0", "1.9.3", "0.1.0", "10.0.0", "2.0.0"];
        v.sort_by(|a, b| version_order(b).cmp(&version_order(a)));
        assert_eq!(v, ["10.0.0", "2.0.0", "1.10.0", "1.9.3", "1.2.0", "0.1.0"]);
        assert!(version_order("01.0.0") == version_order("1.0.0"));
        assert!(version_order("99999999999999999999.0.0") > version_order("9.0.0"));
    }
}
