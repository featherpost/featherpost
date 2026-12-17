//! The audit log page: who did what, when, newest first.

use crate::db::Db;
use crate::repo;
pub use crate::repo::audit::{AuditRow, Group, Who};
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::users::User;

/// Rows per page.
pub const PER_PAGE: u32 = 50;

/// Page `page` (from 1) of the rows matching `group` and `who`, and
/// whether an older page follows. Administrators only.
pub async fn page(
    db: &Db,
    actor: &User,
    group: Group,
    who: Who,
    page: u32,
) -> Result<(Vec<AuditRow>, bool), ServiceError> {
    access::require(actor, Perm::AuditView)?;
    let per_page = i64::from(PER_PAGE);
    let offset = i64::from(page.max(1) - 1) * per_page;
    let mut rows = repo::audit::page(&db.read, group, who, per_page + 1, offset).await?;
    let more = rows.len() as i64 > per_page;
    rows.truncate(PER_PAGE as usize);
    Ok((rows, more))
}

/// The accounts the "who" filter offers: those that appear in the log.
pub async fn actors(db: &Db, actor: &User) -> Result<Vec<(i64, String)>, ServiceError> {
    access::require(actor, Perm::AuditView)?;
    Ok(repo::audit::actors(&db.read).await?)
}
