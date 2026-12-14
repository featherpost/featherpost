//! The snapshot: what one measurement found, kept in memory and in the
//! `storage_snapshot` setting.

use super::{DiskUsage, Level, StorageParts};
use crate::db::Db;
use crate::repo;

/// The setting holding the last snapshot (JSON).
pub const SNAPSHOT_KEY: &str = "storage_snapshot";

/// What the blog's files take, in bytes. No byte counts in two parts, so
/// together they make up the disk used.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Parts {
    /// `media/`, minus the trash share.
    pub images: u64,
    /// `pages/`, minus the trash share and the old versions' share.
    pub html: u64,
    /// The page files of trashed HTML posts and the images only trashed
    /// posts use.
    pub trash: u64,
    /// What the old-revisions cleanup would delete (an estimate): the old
    /// revisions' text (out of `database`) and the old HTML versions (out
    /// of `html`).
    pub revisions: u64,
    /// The database file with its `-wal` and `-shm`, minus the old
    /// revisions' text (floored at 0).
    pub database: u64,
    /// Disk used minus all of the above, floored at 0.
    pub other: u64,
}

/// One measurement.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub disk: DiskUsage,
    pub level: Level,
    /// `None` when only the disk was read (the walk is skipped).
    pub parts: Option<Parts>,
    /// The orphan files found by the same measurement (the estimate of
    /// the cleanup tool "Orphan files"); `None` when not walked, or in a
    /// snapshot stored before they were counted.
    #[serde(default)]
    pub orphans: Option<Orphans>,
    /// RFC 3339 UTC.
    pub measured_at: String,
}

/// The orphan files of a measurement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Orphans {
    pub count: u64,
    pub bytes: u64,
}

/// Keep `snap` in memory and in the `storage_snapshot` setting.
pub async fn store(parts: &StorageParts<'_>, snap: Snapshot) -> anyhow::Result<()> {
    repo::settings::set(&parts.db.write, SNAPSHOT_KEY, &snap).await?;
    *parts.snapshot.write().unwrap_or_else(|p| p.into_inner()) = Some(snap);
    Ok(())
}

/// The last snapshot: from memory, else the stored setting (an unreadable
/// setting is logged and ignored).
pub async fn cached(parts: &StorageParts<'_>) -> Option<Snapshot> {
    if let Some(snap) = parts
        .snapshot
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
    {
        return Some(snap);
    }
    let snap = load(parts.db).await?;
    *parts.snapshot.write().unwrap_or_else(|p| p.into_inner()) = Some(snap.clone());
    Some(snap)
}

/// The stored snapshot, if any and readable.
pub(crate) async fn load(db: &Db) -> Option<Snapshot> {
    match repo::settings::get::<Snapshot>(&db.read, SNAPSHOT_KEY).await {
        Ok(snap) => snap,
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "ignoring the stored storage snapshot");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_stored_before_orphans_were_counted_still_reads() {
        let old = r#"{"disk":{"total":100,"free":40,"used":60},"level":"ok","parts":null,"measured_at":"2026-12-11T00:00:00Z"}"#;
        let snap: Snapshot = serde_json::from_str(old).unwrap();
        assert_eq!(snap.orphans, None);
    }
}
