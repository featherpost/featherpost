//! Sessions outside the three steps: the open session a step works on,
//! the unfinished list, cancel and the expiry sweep.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::services::users::User;
use crate::services::{ServiceError, staging};

use super::session::{Caller, Meta, State};
use super::{ImportParts, SessionSummary, Target, blocking, session};

/// The open session `id` of `actor` (checked on a blocking thread).
pub(super) async fn load_open(
    parts: &ImportParts<'_>,
    actor: &User,
    id: &str,
) -> Result<(PathBuf, Meta), ServiceError> {
    let (tmp, caller, id) = (parts.tmp_dir.clone(), Caller::of(actor), id.to_string());
    blocking(move || {
        let (dir, meta) = session::load(&tmp, caller, &id, jiff::Timestamp::now())?;
        match meta.state {
            State::Open => Ok((dir, meta)),
            State::Confirmed => Err(ServiceError::Conflict("confirmed")),
            State::Uploading => Err(ServiceError::NotFound),
        }
    })
    .await?
}

/// Delete session `id` at once (whatever its state). Waits for the upload
/// slot, so a session is never removed while it is being analysed or
/// confirmed. Returns what the session was for.
pub async fn cancel(
    parts: &ImportParts<'_>,
    actor: &User,
    id: &str,
) -> Result<Target, ServiceError> {
    let (tmp, caller, id) = (parts.tmp_dir.clone(), Caller::of(actor), id.to_string());
    let permit = staging::upload_permit().await;
    blocking(move || {
        let _permit = permit;
        let (dir, meta) = session::load(&tmp, caller, &id, jiff::Timestamp::now())?;
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("cannot remove {}", dir.display()))?;
        Ok(meta.target)
    })
    .await?
}

/// The unfinished (analysed, not confirmed, not expired) sessions of
/// `actor`, newest first.
pub async fn open_sessions(
    parts: &ImportParts<'_>,
    actor: &User,
) -> Result<Vec<SessionSummary>, ServiceError> {
    let (tmp, caller, now) = (
        parts.tmp_dir.clone(),
        Caller::of(actor),
        jiff::Timestamp::now(),
    );
    blocking(move || {
        let mut out: Vec<SessionSummary> = session::list(&tmp)
            .into_iter()
            .filter_map(|(id, dir)| {
                let meta = session::read_meta(&dir).ok()?;
                (caller.may_open(&meta) && meta.state == State::Open && !meta.expired(now))
                    .then_some(SessionSummary {
                        id,
                        name: meta.name,
                        target: meta.target,
                        kind: meta.kind,
                        entry: meta.entry,
                        created_at: meta.created_at,
                    })
            })
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out
    })
    .await
}

/// Remove the sessions in `tmp_dir` past their lifetime at `now` (by
/// `meta.json`'s creation time; without a readable one by the folder's
/// modification time). Returns how many were removed.
pub async fn sweep(tmp_dir: &Path, now: jiff::Timestamp) -> u64 {
    let tmp = tmp_dir.to_path_buf();
    match tokio::task::spawn_blocking(move || session::sweep(&tmp, now)).await {
        Ok(n) => n,
        Err(err) => {
            tracing::warn!(error = %err, "sweeping import sessions failed");
            0
        }
    }
}
