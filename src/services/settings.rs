//! Site settings.

use jiff::tz::TimeZone;
use serde_json::json;

use crate::db::Db;
use crate::render::dates::SiteLanguage;
use crate::repo;
use crate::services::ServiceError;
use crate::services::users::User;

const DEFAULT_SITE_TITLE: &str = "Featherpost";
const DEFAULT_ZONE: &str = "UTC";

/// The blog's public identity and display preferences.
pub struct Site {
    pub title: String,
    pub description: String,
    pub language: SiteLanguage,
    pub timezone: TimeZone,
    pub timezone_name: String,
}

/// Values submitted by the admin Site form.
pub struct SiteInput<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub language: &'a str,
    pub timezone: &'a str,
}

/// The blog's title, or the default when none is set.
pub async fn site_title(db: &Db) -> Result<String, ServiceError> {
    let title: Option<String> = repo::settings::get(&db.read, "site_title").await?;
    Ok(title.unwrap_or_else(|| DEFAULT_SITE_TITLE.to_string()))
}

/// The site settings, with defaults for anything missing or unusable.
pub async fn site(db: &Db) -> Result<Site, ServiceError> {
    let title = site_title(db).await?;
    let description: Option<String> = repo::settings::get(&db.read, "site_description").await?;
    let language: Option<String> = repo::settings::get(&db.read, "site_language").await?;
    let zone: Option<String> = repo::settings::get(&db.read, "site_timezone").await?;
    let language = language
        .as_deref()
        .and_then(SiteLanguage::from_code)
        .unwrap_or(SiteLanguage::En);
    let zone = zone.unwrap_or_else(|| DEFAULT_ZONE.to_string());
    let (timezone, timezone_name) = match TimeZone::get(&zone) {
        Ok(tz) => (tz, zone),
        Err(_) => {
            tracing::warn!(zone = %zone, "unknown site time zone, using UTC");
            (TimeZone::UTC, DEFAULT_ZONE.to_string())
        }
    };
    Ok(Site {
        title,
        description: description.unwrap_or_default(),
        language,
        timezone,
        timezone_name,
    })
}

/// Validate and store the site settings; recorded in the audit log.
pub async fn save_site(db: &Db, actor: &User, input: &SiteInput<'_>) -> Result<(), ServiceError> {
    let title = input.title.trim();
    let description = input.description.trim();
    let zone = input.timezone.trim();
    if title.is_empty() || title.chars().count() > 120 {
        return Err(ServiceError::InvalidInput("error.site_title"));
    }
    if description.chars().count() > 300 {
        return Err(ServiceError::InvalidInput("error.site_description"));
    }
    let language = SiteLanguage::from_code(input.language)
        .ok_or(ServiceError::InvalidInput("error.site_language"))?;
    if zone.is_empty() || TimeZone::get(zone).is_err() {
        return Err(ServiceError::InvalidInput("error.site_timezone"));
    }
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::settings::set(&mut *tx, "site_title", title).await?;
    repo::settings::set(&mut *tx, "site_description", description).await?;
    repo::settings::set(&mut *tx, "site_language", language.code()).await?;
    repo::settings::set(&mut *tx, "site_timezone", zone).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "settings.site_changed",
        Some("settings:site"),
        &json!({ "language": language.code(), "timezone": zone }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    async fn admin(db: &Db) -> User {
        crate::services::users::create_or_reset_admin(
            db,
            "a@example.com",
            "A",
            "correct horse battery staple",
        )
        .await
        .unwrap();
        repo::users::find_by_email(&db.read, "a@example.com")
            .await
            .unwrap()
            .unwrap()
    }

    fn input<'a>(
        title: &'a str,
        description: &'a str,
        language: &'a str,
        timezone: &'a str,
    ) -> SiteInput<'a> {
        SiteInput {
            title,
            description,
            language,
            timezone,
        }
    }

    async fn code(db: &Db, i: &SiteInput<'_>, actor: &User) -> &'static str {
        match save_site(db, actor, i).await {
            Err(ServiceError::InvalidInput(key)) => key,
            other => panic!("expected an input error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn site_title_defaults_when_missing() {
        let (_dir, db) = db::test_db().await;
        sqlx::query("DELETE FROM settings WHERE key = 'site_title'")
            .execute(&db.write)
            .await
            .unwrap();
        assert_eq!(super::site_title(&db).await.unwrap(), "Featherpost");
    }

    #[tokio::test]
    async fn site_defaults() {
        let (_dir, db) = db::test_db().await;
        let site = site(&db).await.unwrap();
        assert_eq!(site.description, "");
        assert_eq!(site.language, SiteLanguage::En);
        assert_eq!(site.timezone_name, "UTC");
    }

    #[tokio::test]
    async fn bad_zone_falls_back_to_utc() {
        let (_dir, db) = db::test_db().await;
        repo::settings::set(&db.write, "site_timezone", "Mars/Base")
            .await
            .unwrap();
        assert_eq!(site(&db).await.unwrap().timezone_name, "UTC");
    }

    #[tokio::test]
    async fn save_site_validates() {
        let (_dir, db) = db::test_db().await;
        let actor = admin(&db).await;
        assert_eq!(
            code(&db, &input("  ", "", "en", "UTC"), &actor).await,
            "error.site_title"
        );
        let long = "a".repeat(121);
        assert_eq!(
            code(&db, &input(&long, "", "en", "UTC"), &actor).await,
            "error.site_title"
        );
        let long = "a".repeat(301);
        assert_eq!(
            code(&db, &input("T", &long, "en", "UTC"), &actor).await,
            "error.site_description"
        );
        assert_eq!(
            code(&db, &input("T", "", "fr", "UTC"), &actor).await,
            "error.site_language"
        );
        assert_eq!(
            code(&db, &input("T", "", "en", "Mars/Base"), &actor).await,
            "error.site_timezone"
        );
        assert_eq!(
            code(&db, &input("T", "", "en", ""), &actor).await,
            "error.site_timezone"
        );

        save_site(
            &db,
            &actor,
            &input(" Nhật ký ", " Mô tả ", "vi", "Asia/Ho_Chi_Minh"),
        )
        .await
        .unwrap();
        let site = site(&db).await.unwrap();
        assert_eq!(site.title, "Nhật ký");
        assert_eq!(site.description, "Mô tả");
        assert_eq!(site.language, SiteLanguage::Vi);
        assert_eq!(site.timezone_name, "Asia/Ho_Chi_Minh");
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE action = 'settings.site_changed'",
        )
        .fetch_one(&db.read)
        .await
        .unwrap();
        assert_eq!(audited, 1);
    }
}
