//! Tool "Compact the database": `VACUUM` on the write connection (the
//! only writer), which gives the free pages inside the database back to
//! the disk. Other writes wait for the connection meanwhile; reads go on
//! through the WAL.
//!
//! It needs free disk at least the database's size (VACUUM writes a new
//! copy) and is refused for a database over [`MAX_BYTES`], which would hold
//! writes for more than a few seconds. The run checks both again.

use anyhow::Context;

use crate::repo;
use crate::services::storage::{database_bytes, read_disk};

use super::{CleanupSource, Failure, Item, Outcome, Preview, Tool};

/// The largest database compacted (1 GB, decimal).
pub const MAX_BYTES: u64 = 1_000_000_000;

/// The one key of a run: the database as a whole.
pub const KEY: &str = "db";

/// Refused: the disk has less free space than the database takes.
pub const NO_ROOM_KEY: &str = "storage.vacuum_no_room";
/// Refused: the database is over [`MAX_BYTES`].
pub const TOO_BIG_KEY: &str = "storage.vacuum_too_big";

/// The database's size now.
async fn size(state: &impl CleanupSource) -> anyhow::Result<u64> {
    let path = state.cleanup_parts().database_path.to_path_buf();
    tokio::task::spawn_blocking(move || database_bytes(&path))
        .await
        .context("cannot measure the database")
}

/// ≈ what VACUUM gives back: the free pages × the page size, plus the WAL
/// file, which the checkpoint after it truncates.
pub async fn estimate(state: &impl CleanupSource) -> Result<u64, crate::services::ServiceError> {
    let parts = state.cleanup_parts();
    let mut conn = parts
        .db
        .read
        .acquire()
        .await
        .context("cannot read the database")?;
    let (free, page) = repo::cleanup::free_pages(&mut conn).await?;
    drop(conn);
    let mut wal = parts.database_path.as_os_str().to_owned();
    wal.push("-wal");
    let wal = tokio::fs::metadata(&wal).await.map_or(0, |m| m.len());
    Ok(u64::try_from(free.saturating_mul(page))
        .unwrap_or(0)
        .saturating_add(wal))
}

/// Why VACUUM cannot run now (a catalog key), if it cannot. A disk that
/// cannot be read refuses too: there may be no room.
pub async fn refusal(state: &impl CleanupSource) -> anyhow::Result<Option<&'static str>> {
    let bytes = size(state).await?;
    Ok(refusal_for(
        bytes,
        read_disk(&state.storage_parts()).ok().map(|d| d.free),
    ))
}

/// The rule: too big first, then no room (or no reading).
fn refusal_for(database: u64, free: Option<u64>) -> Option<&'static str> {
    if database > MAX_BYTES {
        Some(TOO_BIG_KEY)
    } else if free.is_none_or(|free| free < database) {
        Some(NO_ROOM_KEY)
    } else {
        None
    }
}

/// The preview: one item, the database, with ≈ what it gives back; the
/// current size; the refusal, if any.
pub async fn preview(state: &impl CleanupSource) -> Result<Preview, crate::services::ServiceError> {
    let reclaim = estimate(state).await?;
    let current = size(state).await?;
    let label = state
        .cleanup_parts()
        .database_path
        .file_name()
        .map_or_else(|| "database".into(), |n| n.to_string_lossy().into_owned());
    let mut preview = Preview::new(
        Tool::Vacuum,
        vec![Item {
            key: KEY.into(),
            label,
            bytes: reclaim,
            ticked: true,
            tickable: false,
            note: Some("storage.kind_database".into()),
            count: None,
            used_by: Vec::new(),
            thumb: None,
            when: None,
            resize: None,
        }],
    );
    preview.current_bytes = Some(current);
    preview.refused = refusal(state).await?;
    Ok(preview)
}

/// Check again (a refusal now fails the run with its [`Failure`]), then
/// VACUUM and checkpoint on the write connection. Freed is the database's
/// size before minus after.
pub async fn run_one(state: &impl CleanupSource, key: &str) -> anyhow::Result<Outcome> {
    if key != KEY {
        return Ok(Outcome::Skipped);
    }
    if let Some(key) = refusal(state).await? {
        let failure = if key == TOO_BIG_KEY {
            Failure::VacuumTooBig
        } else {
            Failure::VacuumNoRoom
        };
        return Err(failure.into());
    }
    let before = size(state).await?;
    {
        let db = state.cleanup_parts().db;
        let mut conn = db
            .write
            .acquire()
            .await
            .context("cannot get the write connection")?;
        repo::cleanup::vacuum(&mut conn).await?;
    }
    let after = size(state).await?;
    Ok(Outcome::Done {
        freed: before.saturating_sub(after),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_rule() {
        assert_eq!(refusal_for(10, Some(10)), None);
        assert_eq!(refusal_for(10, Some(9)), Some(NO_ROOM_KEY));
        assert_eq!(refusal_for(10, None), Some(NO_ROOM_KEY));
        assert_eq!(refusal_for(MAX_BYTES, Some(u64::MAX)), None);
        assert_eq!(
            refusal_for(MAX_BYTES + 1, Some(u64::MAX)),
            Some(TOO_BIG_KEY)
        );
    }
}
