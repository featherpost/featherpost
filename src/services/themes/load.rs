//! Loading an installed version: activation, previews, and the active
//! theme at startup.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::json;

use fp_theme::{Theme, ThemeLoadError};

use super::keys::{Key, parse_key};
use super::{ACTIVE_SETTING, ThemeParts, active_key, invalid};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::users::User;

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
