//! The site reset ("restore defaults"): settings on the allowlist go back to
//! their defaults and the traces of testing are cleared
//! ([`repo::site_reset`]), while posts, media and members stay. The reset is
//! for admins, needs the site title typed back, waits for a running backup or
//! cleanup, and is refused while a configured backup does not cover the
//! current state.

use std::collections::BTreeSet;

use jiff::Timestamp;
use serde_json::json;
use sqlx::SqliteConnection;

use crate::db::Db;
use crate::render::slug::slugify;
use crate::repo;
use crate::repo::site_reset::{Cleared, Kept};
use crate::repo::users::User;
use crate::services::backup::run::LAST_SEQ_KEY;
use crate::services::backup::{self, BackupParts, LAST_SUCCESS_AT_KEY};
use crate::services::themes::ThemeParts;
use crate::services::views::Views;
use crate::services::{ServiceError, access, settings, staging};

/// The parts of the state a reset works on.
pub struct ResetParts<'a> {
    pub db: &'a Db,
    pub themes: ThemeParts<'a>,
    pub backup: BackupParts<'a>,
    pub views: &'a Views,
}

/// Whether a backup protects the current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// The last backup covers the current state; `backup_at` is when the
    /// last successful backup finished, when known.
    Ready { backup_at: Option<Timestamp> },
    /// A destination is configured but changes were made since the last
    /// backup: back up first.
    NeedsBackup,
    /// No backup to rely on: no usable destination, or (`failing`) the
    /// newest attempt failed. The reset is allowed after a warning.
    NoBackup { failing: bool },
}

/// What the confirm page shows.
#[derive(Debug)]
pub struct Preview {
    pub gate: Gate,
    /// What a reset would clear now.
    pub counts: Cleared,
    /// What it keeps.
    pub kept: Kept,
    /// The first day of the page views it would clear (`YYYY-MM-DD`).
    pub views_since: Option<String>,
    /// A backup or cleanup run is in progress: the reset must wait.
    pub busy: bool,
    /// The word to type back: see [`confirm_word`].
    pub confirm_word: String,
}

/// The gate, the counts and the busy state for the confirm page.
pub async fn preview(parts: &ResetParts<'_>, actor: &User) -> Result<Preview, ServiceError> {
    access::require_admin(actor)?;
    let mut conn = parts.db.read.acquire().await.map_err(anyhow::Error::from)?;
    let gate = gate(&mut conn, &parts.backup).await?;
    let busy = busy(&mut conn).await?;
    drop(conn);
    let counts = repo::site_reset::counts(&parts.db.read).await?;
    let kept = repo::site_reset::kept(&parts.db.read).await?;
    let views_since = repo::site_reset::first_view_day(&parts.db.read).await?;
    let confirm_word = confirm_word(&settings::site_title(parts.db).await?);
    Ok(Preview {
        gate,
        counts,
        kept,
        views_since,
        busy,
        confirm_word,
    })
}

/// The word an admin types to confirm a reset: the site title without
/// accents, spaces or punctuation, in capitals ("Ghi chép nhỏ" →
/// `GHICHEPNHO`); `RESET` when the title has no Latin letter or digit.
pub fn confirm_word(title: &str) -> String {
    let word = slugify(title).replace('-', "").to_ascii_uppercase();
    if word.is_empty() {
        "RESET".to_string()
    } else {
        word
    }
}

/// Reset the site when `typed_title` is exactly (spaces included) the
/// [`confirm_word`] of the site title. Refused
/// with `error.reset_busy` while a backup or cleanup runs and with
/// `error.reset_needs_backup` while the backup lags behind.
pub async fn reset(
    parts: &ResetParts<'_>,
    actor: &User,
    typed_title: &str,
) -> Result<Cleared, ServiceError> {
    access::require_admin(actor)?;
    // A view flush in progress finishes first and none starts until the
    // pending views are dropped: none counted before the reset is written
    // after it. Same order as the flush: this, then the write connection.
    let views_held = parts.views.hold_writes().await;
    // The write lock is taken at once: no backup or cleanup can start, and
    // nothing can change the state the gate looks at, before the commit.
    let mut tx = parts.db.begin_immediate().await?;
    if busy(&mut tx).await? {
        return Err(ServiceError::InvalidInput("error.reset_busy"));
    }
    if gate(&mut tx, &parts.backup).await? == Gate::NeedsBackup {
        return Err(ServiceError::InvalidInput("error.reset_needs_backup"));
    }
    let title = settings::site_title_on(&mut *tx).await?;
    if typed_title != confirm_word(&title) {
        return Err(ServiceError::InvalidInput("error.reset_title"));
    }

    let cleared = repo::site_reset::wipe(&mut tx).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "site.reset",
        Some("settings:system"),
        &json!(cleared),
    )
    .await?;
    // A reset is always a change for the backup, even one that found no
    // tracked row to delete (the audit log and notifications are not
    // tracked): the next reset needs a new backup first.
    repo::backups::bump_content(&mut *tx).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;

    let themes = &parts.themes;
    themes.set_active(themes.builtin.clone());
    themes.set_preview(None);
    parts.views.discard();
    drop(views_held);
    for (name, version) in &cleared.themes {
        staging::remove_dir(&themes.version_dir(name, version));
    }
    for name in uploaded_names(&cleared) {
        // Only when empty; a concurrent upload's temporary folder keeps it.
        let dir = themes.themes_dir.join(name);
        if let Err(err) = std::fs::remove_dir(&dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(dir = %dir.display(), error = %err, "cannot remove theme folder");
        }
    }
    themes.pages.clear_pages();
    tracing::info!(user = actor.id, ?cleared, "site reset");
    Ok(cleared)
}

/// The theme names in `cleared`, each once.
fn uploaded_names(cleared: &Cleared) -> BTreeSet<&str> {
    cleared.themes.iter().map(|(n, _)| n.as_str()).collect()
}

/// Whether a backup or cleanup run is in progress.
async fn busy(conn: &mut SqliteConnection) -> anyhow::Result<bool> {
    Ok(repo::backups::running_run(&mut *conn).await?.is_some()
        || repo::cleanup::running(&mut *conn).await?.is_some())
}

/// The backup gate, read on `conn`.
async fn gate(conn: &mut SqliteConnection, backup: &BackupParts<'_>) -> anyhow::Result<Gate> {
    if backup::usable(backup).is_empty() {
        return Ok(Gate::NoBackup { failing: false });
    }
    // The newest finished run is newer than the last success when it failed.
    let newest = repo::backups::last_finished_backup(&mut *conn).await?;
    if newest.is_some_and(|run| run.status == "failed") {
        return Ok(Gate::NoBackup { failing: true });
    }
    let seq = repo::backups::content_seq(&mut *conn).await?;
    let last_seq: Option<i64> = repo::settings::get(&mut *conn, LAST_SEQ_KEY).await?;
    if last_seq.is_none_or(|last| last < seq) {
        return Ok(Gate::NeedsBackup);
    }
    let backup_at = match repo::backups::last_success(&mut *conn).await? {
        Some(run) => run.finished_at,
        // Runs are purged after 90 days; the setting stays.
        None => repo::settings::get(&mut *conn, LAST_SUCCESS_AT_KEY).await?,
    };
    Ok(Gate::Ready {
        backup_at: backup_at.and_then(|at| at.parse().ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::confirm_word;

    #[test]
    fn confirm_word_drops_accents_spaces_and_case() {
        assert_eq!(confirm_word("Ghi chép nhỏ"), "GHICHEPNHO");
        assert_eq!(confirm_word("Đường về – 2026!"), "DUONGVE2026");
        assert_eq!(confirm_word("Featherpost"), "FEATHERPOST");
    }

    #[test]
    fn confirm_word_without_latin_letters_is_reset() {
        assert_eq!(confirm_word("日本の日記"), "RESET");
        assert_eq!(confirm_word("  "), "RESET");
    }
}
