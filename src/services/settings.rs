//! Site settings.

use crate::db::Db;
use crate::repo;
use crate::services::ServiceError;

const DEFAULT_SITE_TITLE: &str = "Featherpost";

/// The blog's title, or the default when none is set.
pub async fn site_title(db: &Db) -> Result<String, ServiceError> {
    let title: Option<String> = repo::settings::get(&db.read, "site_title").await?;
    Ok(title.unwrap_or_else(|| DEFAULT_SITE_TITLE.to_string()))
}

#[cfg(test)]
mod tests {
    use crate::db;

    #[tokio::test]
    async fn site_title_defaults_when_missing() {
        let (_dir, db) = db::test_db().await;
        sqlx::query("DELETE FROM settings WHERE key = 'site_title'")
            .execute(&db.write)
            .await
            .unwrap();
        assert_eq!(super::site_title(&db).await.unwrap(), "Featherpost");
    }
}
