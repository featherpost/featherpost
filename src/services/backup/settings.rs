//! Settings › Backup: the choices, the stored values with their defaults,
//! and saving the form.

use jiff::Timestamp;
use jiff::civil::Time;
use serde_json::{Value, json};

use super::destinations::{pick, sync_configured, usable};
use super::{BackupParts, DESTINATION_KEY, Destination, EVERY_HOURS_KEY, KEEP_KEY, START_KEY};
use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access};

/// The choices of "Tần suất" (hours between runs).
pub const EVERY_HOURS: [u8; 4] = [1, 6, 12, 24];
/// The choices of "Giữ lại" (backups kept).
pub const KEEP: [u16; 5] = [7, 14, 30, 60, 90];
pub const DEFAULT_EVERY_HOURS: u8 = 6;
pub const DEFAULT_START: Time = jiff::civil::time(3, 0, 0, 0);
pub const DEFAULT_KEEP: u16 = 14;

/// Settings › Backup as stored, with defaults for anything missing or
/// unusable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupSettings {
    /// The chosen destination; `None` means the default (see [`super::active`]).
    pub destination: Option<Destination>,
    pub every_hours: u8,
    pub start: Time,
    pub keep: u16,
}

/// Values submitted by the Settings › Backup form.
pub struct SettingsInput<'a> {
    pub destination: &'a str,
    pub every_hours: &'a str,
    pub start: &'a str,
    pub keep: &'a str,
}

/// What saving changed for the next run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveOutcome {
    /// Backups the next successful run will delete (a lower "Giữ lại").
    pub will_remove: u32,
}

/// `HH:MM`, two digits each.
fn parse_start(text: &str) -> Option<Time> {
    let (hour, minute) = text.split_once(':')?;
    let two_digits = |p: &str| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit());
    if !two_digits(hour) || !two_digits(minute) {
        return None;
    }
    Time::new(hour.parse().ok()?, minute.parse().ok()?, 0, 0).ok()
}

fn parse_every(text: &str) -> Option<u8> {
    text.parse().ok().filter(|v| EVERY_HOURS.contains(v))
}

fn parse_keep(text: &str) -> Option<u16> {
    text.parse().ok().filter(|v| KEEP.contains(v))
}

fn format_start(start: Time) -> String {
    start.strftime("%H:%M").to_string()
}

/// The stored backup settings.
pub async fn settings(db: &Db) -> anyhow::Result<BackupSettings> {
    let found: std::collections::HashMap<String, Value> = repo::settings::get_many(
        &db.read,
        &[DESTINATION_KEY, EVERY_HOURS_KEY, START_KEY, KEEP_KEY],
    )
    .await?;
    let text = |key: &str| found.get(key).and_then(Value::as_str);
    let number = |key: &str| {
        found
            .get(key)
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
    };
    Ok(BackupSettings {
        destination: text(DESTINATION_KEY).and_then(Destination::from_code),
        every_hours: number(EVERY_HOURS_KEY)
            .as_deref()
            .and_then(parse_every)
            .unwrap_or(DEFAULT_EVERY_HOURS),
        start: text(START_KEY)
            .and_then(parse_start)
            .unwrap_or(DEFAULT_START),
        keep: number(KEEP_KEY)
            .as_deref()
            .and_then(parse_keep)
            .unwrap_or(DEFAULT_KEEP),
    })
}

/// Validate and store Settings › Backup, wake the job, and say how many
/// backups the next success will remove. Audited as `settings.backup` with
/// the changed field names.
pub async fn save_settings(
    parts: &BackupParts<'_>,
    actor: &User,
    input: &SettingsInput<'_>,
) -> Result<SaveOutcome, ServiceError> {
    access::require(actor, Perm::BackupManage)?;
    let usable = usable(parts);
    let destination = match input.destination.trim() {
        "" => None,
        code => Some(
            Destination::from_code(code)
                .filter(|d| usable.contains(d))
                .ok_or(ServiceError::InvalidInput("error.backup_destination"))?,
        ),
    };
    let every_hours = parse_every(input.every_hours.trim())
        .ok_or(ServiceError::InvalidInput("error.backup_every"))?;
    let start =
        parse_start(input.start.trim()).ok_or(ServiceError::InvalidInput("error.backup_start"))?;
    let keep =
        parse_keep(input.keep.trim()).ok_or(ServiceError::InvalidInput("error.backup_keep"))?;
    let new = BackupSettings {
        destination,
        every_hours,
        start,
        keep,
    };
    let old = settings(parts.db).await?;
    let changed: Vec<&str> = [
        ("destination", old.destination != new.destination),
        ("every_hours", old.every_hours != new.every_hours),
        ("start", old.start != new.start),
        ("keep", old.keep != new.keep),
    ]
    .into_iter()
    .filter_map(|(name, differs)| differs.then_some(name))
    .collect();
    let destination_code = new.destination.map_or("", Destination::code);
    let start_text = format_start(new.start);

    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::settings::set(&mut *tx, DESTINATION_KEY, destination_code).await?;
    repo::settings::set(&mut *tx, EVERY_HOURS_KEY, &new.every_hours).await?;
    repo::settings::set(&mut *tx, START_KEY, &start_text).await?;
    repo::settings::set(&mut *tx, KEEP_KEY, &new.keep).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "settings.backup",
        Some("settings:backup"),
        &json!({
            "changed": changed,
            "destination": destination_code,
            "every_hours": new.every_hours,
            "start": start_text,
            "keep": new.keep,
        }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;

    sync_configured(parts.db, !usable.is_empty(), Timestamp::now()).await?;
    // The job recomputes its next slot.
    parts.wake.notify_one();
    let will_remove = match pick(new.destination, &usable) {
        Some(d) => {
            let kept = repo::backups::count_objects(&parts.db.read, d.code(), "manifest").await?;
            u32::try_from((kept - i64::from(new.keep)).max(0)).unwrap_or(u32::MAX)
        }
        None => 0,
    };
    Ok(SaveOutcome { will_remove })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::backup::test_support::{S3_VARS, app_state, user};

    fn input<'a>(
        destination: &'a str,
        every: &'a str,
        start: &'a str,
        keep: &'a str,
    ) -> SettingsInput<'a> {
        SettingsInput {
            destination,
            every_hours: every,
            start,
            keep,
        }
    }

    #[tokio::test]
    async fn defaults_6h_0300_keep14() {
        let (_dir, state) = app_state(&[]).await;
        let got = settings(&state.db).await.unwrap();
        assert_eq!(
            got,
            BackupSettings {
                destination: None,
                every_hours: 6,
                start: jiff::civil::time(3, 0, 0, 0),
                keep: 14,
            }
        );
        // Unusable stored values fall back to the defaults too.
        repo::settings::set(&state.db.write, EVERY_HOURS_KEY, &5)
            .await
            .unwrap();
        repo::settings::set(&state.db.write, START_KEY, "25:00")
            .await
            .unwrap();
        repo::settings::set(&state.db.write, DESTINATION_KEY, "ftp")
            .await
            .unwrap();
        assert_eq!(settings(&state.db).await.unwrap(), got);
    }

    #[tokio::test]
    async fn save_rejects_bad_values() {
        let (_dir, state) = app_state(S3_VARS).await;
        let actor = user(&state).await;
        let parts = state.backup_parts();
        for (bad, key) in [
            (input("ftp", "6", "03:00", "14"), "error.backup_destination"),
            // Drive is not usable: no Google client.
            (
                input("drive", "6", "03:00", "14"),
                "error.backup_destination",
            ),
            (input("s3", "5", "03:00", "14"), "error.backup_every"),
            (input("s3", "", "03:00", "14"), "error.backup_every"),
            (input("s3", "6", "3:00", "14"), "error.backup_start"),
            (input("s3", "6", "24:00", "14"), "error.backup_start"),
            (input("s3", "6", "ab:cd", "14"), "error.backup_start"),
            (input("s3", "6", "03:60", "14"), "error.backup_start"),
            (input("s3", "6", "03:00", "10"), "error.backup_keep"),
            (input("s3", "6", "03:00", "x"), "error.backup_keep"),
        ] {
            match save_settings(&parts, &actor, &bad).await {
                Err(ServiceError::InvalidInput(got)) => assert_eq!(got, key),
                other => panic!("expected {key}, got {other:?}"),
            }
        }
        // Nothing was stored.
        assert_eq!(
            settings(&state.db).await.unwrap(),
            BackupSettings {
                destination: None,
                every_hours: 6,
                start: DEFAULT_START,
                keep: 14,
            }
        );
        // Good values are stored.
        save_settings(&parts, &actor, &input("s3", "12", "21:30", "30"))
            .await
            .unwrap();
        assert_eq!(
            settings(&state.db).await.unwrap(),
            BackupSettings {
                destination: Some(Destination::S3),
                every_hours: 12,
                start: jiff::civil::time(21, 30, 0, 0),
                keep: 30,
            }
        );
    }

    #[tokio::test]
    async fn save_audits_changed_fields() {
        let (_dir, state) = app_state(S3_VARS).await;
        let actor = user(&state).await;
        let parts = state.backup_parts();
        save_settings(&parts, &actor, &input("", "6", "03:00", "30"))
            .await
            .unwrap();
        save_settings(&parts, &actor, &input("s3", "24", "04:15", "30"))
            .await
            .unwrap();
        let rows: Vec<(Option<i64>, String, String)> = sqlx::query_as(
            "SELECT user_id, target, detail FROM audit_log WHERE action = 'settings.backup' \
             ORDER BY id",
        )
        .fetch_all(&state.db.read)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, Some(actor.id));
        assert_eq!(rows[0].1, "settings:backup");
        let first: Value = serde_json::from_str(&rows[0].2).unwrap();
        assert_eq!(first["changed"], json!(["keep"]));
        assert_eq!(first["keep"], json!(30));
        let second: Value = serde_json::from_str(&rows[1].2).unwrap();
        assert_eq!(
            second["changed"],
            json!(["destination", "every_hours", "start"])
        );
        assert_eq!(second["destination"], json!("s3"));
        assert_eq!(second["start"], json!("04:15"));
    }

    #[tokio::test]
    async fn lowering_keep_reports_will_remove() {
        let (_dir, state) = app_state(S3_VARS).await;
        let actor = user(&state).await;
        let mut conn = state.db.write.acquire().await.unwrap();
        for i in 0..20 {
            repo::backups::insert_object(
                &mut conn,
                &repo::backups::NewObject {
                    destination: "s3".into(),
                    chain: "c".into(),
                    kind: "manifest".into(),
                    name: format!("m{i}"),
                    remote_id: None,
                    stamp: format!("{i:02}"),
                    size: 1,
                    sha256: "00".into(),
                    unreadable: false,
                },
            )
            .await
            .unwrap();
        }
        drop(conn);
        let parts = state.backup_parts();
        let out = save_settings(&parts, &actor, &input("s3", "6", "03:00", "7"))
            .await
            .unwrap();
        assert_eq!(out.will_remove, 13);
        let out = save_settings(&parts, &actor, &input("s3", "6", "03:00", "30"))
            .await
            .unwrap();
        assert_eq!(out.will_remove, 0);
    }
}
