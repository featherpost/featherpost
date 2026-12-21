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

/// The rows matching `group` and `who` on page `page` (from 1; a page past
/// the end is the last one), the page shown, and whether an older page
/// follows. Administrators only.
pub async fn page(
    db: &Db,
    actor: &User,
    group: Group,
    who: Who,
    page: u32,
) -> Result<(Vec<AuditRow>, u32, bool), ServiceError> {
    access::require(actor, Perm::AuditView)?;
    let mut page = page.max(1);
    let (mut rows, mut more) = fetch(db, group, who, page).await?;
    if rows.is_empty() && page > 1 {
        let total = repo::audit::count(&db.read, group, who).await?;
        let last = (total + i64::from(PER_PAGE) - 1) / i64::from(PER_PAGE);
        page = u32::try_from(last.max(1)).unwrap_or(1);
        (rows, more) = fetch(db, group, who, page).await?;
    }
    Ok((rows, page, more))
}

/// One page of rows and whether more follow.
async fn fetch(
    db: &Db,
    group: Group,
    who: Who,
    page: u32,
) -> Result<(Vec<AuditRow>, bool), ServiceError> {
    let per_page = i64::from(PER_PAGE);
    let offset = i64::from(page - 1) * per_page;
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
