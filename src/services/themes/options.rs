//! The saved options of a theme name, shared by all its versions.

use serde_json::json;
use sqlx::SqliteExecutor;

use super::{ThemeParts, refused};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::users::User;

/// The setting holding the saved options of the theme named `name`.
pub fn options_setting(name: &str) -> String {
    format!("theme_options.{name}")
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
}
