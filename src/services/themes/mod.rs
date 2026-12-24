//! Installed themes: upload from a zip, list, activate, delete, saved
//! options, and the active theme at startup.
//!
//! Uploaded versions live side by side in `DATA_DIR/themes/<name>/<version>/`
//! with one `themes` row each; the built-in theme has neither. The
//! `active_theme` setting names the live theme (`default` or
//! `name@version`); `theme_options.<name>` holds the saved options of a
//! theme name, shared by all its versions.

mod export;
mod install;
mod keys;
mod listing;
mod load;
mod options;

use std::path::PathBuf;
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, RwLock};

use sqlx::SqliteExecutor;

use fp_theme::{BUILTIN_NAME, Theme, ThemeLoadError};

use crate::db::Db;
use crate::repo;
use crate::services::{ClearPages, ServiceError};

pub use export::{BUILTIN_COPY_NAME, ThemeZip, export};
pub(crate) use install::install_from_store;
pub use install::{delete, install};
pub use keys::{compare_versions, is_key};
pub use listing::{InstalledTheme, check_previewable, has_screenshot, list, screenshot};
pub use load::{activate, load_active, load_preview};
pub use options::{options_setting, save_options, saved_options};

/// Largest theme zip accepted, in bytes (20 MiB); `web::extract` and the
/// admin read it here.
pub use fp_theme::check::THEME_ZIP_MAX;

/// The setting naming the active theme.
const ACTIVE_SETTING: &str = "active_theme";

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
    pub(crate) fn version_dir(&self, name: &str, version: &str) -> PathBuf {
        self.themes_dir.join(name).join(version)
    }
}

/// A theme operation refused with the catalog `key` and its `{detail}`.
fn refused(key: &'static str, detail: Option<String>) -> ServiceError {
    ServiceError::Refused { key, detail }
}

/// A theme that fails its checks, with the file and reason as the detail.
fn invalid(err: &ThemeLoadError) -> ServiceError {
    refused("error.theme_invalid", Some(err.to_string()))
}

/// The key the `active_theme` setting holds (`default` when unset).
async fn active_key(db: impl SqliteExecutor<'_>) -> Result<String, ServiceError> {
    let key: Option<String> = repo::settings::get(db, ACTIVE_SETTING).await?;
    Ok(key.unwrap_or_else(|| BUILTIN_NAME.to_string()))
}

fn internal(err: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(anyhow::anyhow!("{err}"))
}

#[cfg(test)]
mod tests {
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
}
