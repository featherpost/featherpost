//! The backup destinations: which ones are usable, which one is active,
//! and a client for it.

use jiff::Timestamp;

use super::{BackupError, BackupParts, CONFIGURED_AT_KEY, settings};
use crate::config::Config;
use crate::db::Db;
use crate::repo;
use crate::services::remote::drive_connect::DriveToken;
use crate::services::remote::{self, Remote};

/// Where backups go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Drive,
    S3,
}

impl Destination {
    pub fn code(self) -> &'static str {
        match self {
            Self::Drive => "drive",
            Self::S3 => "s3",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "drive" => Some(Self::Drive),
            "s3" => Some(Self::S3),
            _ => None,
        }
    }
}

/// The saved Drive connection; an unreadable `drive.json` counts as none
/// (logged).
pub(super) fn drive_token(cfg: &Config) -> Option<DriveToken> {
    remote::drive_connect::load_token(&cfg.secrets_dir()).unwrap_or_else(|err| {
        tracing::warn!(err = %format!("{err:#}"), "cannot read the Drive connection");
        None
    })
}

pub(super) fn usable_with(cfg: &Config, drive_connected: bool) -> Vec<Destination> {
    let mut found = Vec::new();
    if cfg.google.is_some() && drive_connected {
        found.push(Destination::Drive);
    }
    if cfg.backup.s3.is_some() {
        found.push(Destination::S3);
    }
    found
}

/// The chosen destination if usable, else the first usable one.
pub(super) fn pick(chosen: Option<Destination>, usable: &[Destination]) -> Option<Destination> {
    chosen
        .filter(|d| usable.contains(d))
        .or_else(|| usable.first().copied())
}

/// The destinations that can be used now, Drive first: Drive needs the
/// Google client and a saved connection (`drive.json`), S3 its config.
pub fn usable(parts: &BackupParts<'_>) -> Vec<Destination> {
    usable_with(parts.cfg, drive_token(parts.cfg).is_some())
}

/// The chosen destination if usable, else Drive if usable, else S3.
pub async fn active(parts: &BackupParts<'_>) -> anyhow::Result<Option<Destination>> {
    let chosen = settings(parts.db).await?.destination;
    Ok(pick(chosen, &usable(parts)))
}

/// A client for `d`; fails when `d` is not usable.
pub fn open_remote(parts: &BackupParts<'_>, d: Destination) -> anyhow::Result<Box<dyn Remote>> {
    match d {
        Destination::Drive => {
            let client = parts.cfg.google.clone().ok_or(BackupError::NotConfigured)?;
            let token = remote::drive_connect::load_token(&parts.cfg.secrets_dir())?
                .ok_or(BackupError::NotConfigured)?;
            Ok(Box::new(remote::drive::Drive::new(
                parts.drive.clone(),
                client,
                token,
            )))
        }
        Destination::S3 => {
            let cfg = parts
                .cfg
                .backup
                .s3
                .as_ref()
                .ok_or(BackupError::NotConfigured)?;
            Ok(Box::new(remote::s3::S3::new(cfg)))
        }
    }
}

/// Keep [`CONFIGURED_AT_KEY`] in step: set to `now` when a destination is
/// usable and it is not set yet, removed when none is usable.
pub async fn sync_configured_at(parts: &BackupParts<'_>, now: Timestamp) -> anyhow::Result<()> {
    sync_configured(parts.db, !usable(parts).is_empty(), now).await
}

pub(super) async fn sync_configured(
    db: &Db,
    any_usable: bool,
    now: Timestamp,
) -> anyhow::Result<()> {
    let set = repo::settings::get_raw(&db.read, CONFIGURED_AT_KEY)
        .await?
        .is_some();
    if any_usable && !set {
        repo::settings::set(&db.write, CONFIGURED_AT_KEY, &crate::db::timestamp(now)).await?;
    } else if !any_usable && set {
        repo::settings::delete(&db.write, CONFIGURED_AT_KEY).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppState;
    use crate::services::backup::DESTINATION_KEY;
    use crate::services::backup::status;
    use crate::services::backup::test_support::{GOOGLE_VARS, S3_VARS, app_state, connect_drive};

    async fn configured_at(state: &AppState) -> Option<String> {
        repo::settings::get(&state.db.read, CONFIGURED_AT_KEY)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn active_prefers_chosen_then_drive() {
        let vars: Vec<_> = S3_VARS.iter().chain(GOOGLE_VARS).copied().collect();
        let (_dir, state) = app_state(&vars).await;
        let parts = state.backup_parts();
        // Google client set but not connected: S3 only.
        assert_eq!(usable(&parts), vec![Destination::S3]);
        assert_eq!(active(&parts).await.unwrap(), Some(Destination::S3));
        connect_drive(&state);
        assert_eq!(usable(&parts), vec![Destination::Drive, Destination::S3]);
        // None chosen: Drive.
        assert_eq!(active(&parts).await.unwrap(), Some(Destination::Drive));
        // The chosen one wins.
        repo::settings::set(&state.db.write, DESTINATION_KEY, "s3")
            .await
            .unwrap();
        assert_eq!(active(&parts).await.unwrap(), Some(Destination::S3));
        assert_eq!(open_remote(&parts, Destination::S3).unwrap().kind(), "s3");
        assert_eq!(
            open_remote(&parts, Destination::Drive).unwrap().kind(),
            "drive"
        );
        // Drive chosen but disconnected: S3.
        repo::settings::set(&state.db.write, DESTINATION_KEY, "drive")
            .await
            .unwrap();
        remote::drive_connect::delete_token(&state.cfg.secrets_dir()).unwrap();
        assert_eq!(active(&parts).await.unwrap(), Some(Destination::S3));
        assert!(open_remote(&parts, Destination::Drive).is_err());

        let (_dir, bare) = app_state(&[]).await;
        let parts = bare.backup_parts();
        assert!(usable(&parts).is_empty());
        assert_eq!(active(&parts).await.unwrap(), None);
        assert!(open_remote(&parts, Destination::S3).is_err());
    }

    #[tokio::test]
    async fn configured_at_set_when_first_usable() {
        // S3 from the environment: set at start.
        let (_dir, s3) = app_state(S3_VARS).await;
        assert!(configured_at(&s3).await.is_some());

        let (_dir, state) = app_state(GOOGLE_VARS).await;
        let parts = state.backup_parts();
        assert_eq!(configured_at(&state).await, None);
        let t1: Timestamp = "2026-12-12T01:00:00Z".parse().unwrap();
        let t2: Timestamp = "2026-12-12T02:00:00Z".parse().unwrap();
        sync_configured_at(&parts, t1).await.unwrap();
        assert_eq!(configured_at(&state).await, None);
        connect_drive(&state);
        sync_configured_at(&parts, t1).await.unwrap();
        let first = configured_at(&state).await;
        assert_eq!(first.as_deref(), Some("2026-12-12T01:00:00.000Z"));
        // Written once.
        status(&parts, t2, None).await.unwrap();
        assert_eq!(configured_at(&state).await, first);
        // Cleared when nothing is usable.
        remote::drive_connect::delete_token(&state.cfg.secrets_dir()).unwrap();
        status(&parts, t2, None).await.unwrap();
        assert_eq!(configured_at(&state).await, None);
    }
}
