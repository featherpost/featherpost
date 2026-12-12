//! The blog's font choice: stored settings and their validation.

use crate::security::permissions::Perm;
use crate::services::access;
use std::collections::HashMap;

use serde_json::json;

use crate::db::Db;
use crate::render::fonts::{self, FontChoice, Scale};
use crate::repo;
use crate::services::ServiceError;
use crate::services::users::User;

const KEYS: [&str; 3] = ["font_heading", "font_body", "font_scale"];

/// Values submitted by the admin Fonts form; `""` is the theme default
/// (and the normal size).
pub struct FontsInput<'a> {
    pub heading: &'a str,
    pub body: &'a str,
    pub scale: &'a str,
}

/// The stored choice. Unknown or unreadable values count as absent.
pub async fn choice(db: &Db) -> Result<FontChoice, ServiceError> {
    let found: HashMap<String, String> = repo::settings::get_many(&db.read, &KEYS).await?;
    let family = |key: &str| found.get(key).and_then(|name| fonts::family(name));
    Ok(FontChoice {
        heading: family("font_heading"),
        body: family("font_body"),
        scale: found
            .get("font_scale")
            .and_then(|code| Scale::from_code(code))
            .unwrap_or_default(),
    })
}

/// Validate and store the font choice; recorded in the audit log.
pub async fn save(db: &Db, actor: &User, input: &FontsInput<'_>) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    let pick = |name: &str| -> Result<Option<&'static fonts::Family>, ServiceError> {
        if name.is_empty() {
            return Ok(None);
        }
        fonts::family(name)
            .map(Some)
            .ok_or(ServiceError::InvalidInput("error.font_family"))
    };
    let heading = pick(input.heading)?;
    let body = pick(input.body)?;
    let scale = if input.scale.is_empty() {
        Scale::Normal
    } else {
        Scale::from_code(input.scale).ok_or(ServiceError::InvalidInput("error.font_scale"))?
    };
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    for (key, name) in [
        ("font_heading", heading.map(|f| f.name)),
        ("font_body", body.map(|f| f.name)),
    ] {
        match name {
            Some(name) => repo::settings::set(&mut *tx, key, name).await?,
            None => repo::settings::delete(&mut *tx, key).await?,
        }
    }
    match scale {
        Scale::Normal => repo::settings::delete(&mut *tx, "font_scale").await?,
        other => repo::settings::set(&mut *tx, "font_scale", other.code()).await?,
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "settings.fonts",
        Some("settings:fonts"),
        &json!({
            "heading": heading.map(|f| f.name),
            "body": body.map(|f| f.name),
            "scale": scale.value().map(|_| scale.code()),
        }),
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
        repo::users::find_by_username(&db.read, "a@example.com")
            .await
            .unwrap()
            .unwrap()
    }

    fn input<'a>(heading: &'a str, body: &'a str, scale: &'a str) -> FontsInput<'a> {
        FontsInput {
            heading,
            body,
            scale,
        }
    }

    #[tokio::test]
    async fn unknown_stored_values_read_as_default() {
        let (_dir, db) = db::test_db().await;
        repo::settings::set(&db.write, "font_body", "Wingdings")
            .await
            .unwrap();
        repo::settings::set(&db.write, "font_scale", "huge")
            .await
            .unwrap();
        assert_eq!(choice(&db).await.unwrap(), FontChoice::default());
    }

    #[tokio::test]
    async fn unknown_family_is_rejected_and_nothing_is_written() {
        let (_dir, db) = db::test_db().await;
        let actor = admin(&db).await;
        let err = save(&db, &actor, &input("Nope", "Lora", "large"))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ServiceError::InvalidInput("error.font_family")
        ));
        let err = save(&db, &actor, &input("", "", "huge")).await.unwrap_err();
        assert!(matches!(
            err,
            ServiceError::InvalidInput("error.font_scale")
        ));
        assert_eq!(choice(&db).await.unwrap(), FontChoice::default());
        let keys: Vec<String> =
            sqlx::query_scalar("SELECT key FROM settings WHERE key LIKE 'font_%'")
                .fetch_all(&db.read)
                .await
                .unwrap();
        assert!(keys.is_empty(), "{keys:?}");
    }

    #[tokio::test]
    async fn save_round_trips_and_audits() {
        let (_dir, db) = db::test_db().await;
        let actor = admin(&db).await;
        save(&db, &actor, &input("Playfair Display", "", "large"))
            .await
            .unwrap();
        let got = choice(&db).await.unwrap();
        assert_eq!(got.heading.unwrap().name, "Playfair Display");
        assert!(got.body.is_none());
        assert_eq!(got.scale, Scale::Large);
        let detail: String = sqlx::query_scalar(
            "SELECT detail FROM audit_log WHERE action = 'settings.fonts' AND target = 'settings:fonts'",
        )
        .fetch_one(&db.read)
        .await
        .unwrap();
        let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
        assert_eq!(
            detail,
            json!({"heading": "Playfair Display", "body": null, "scale": "large"})
        );
        save(&db, &actor, &input("", "", "")).await.unwrap();
        assert_eq!(choice(&db).await.unwrap(), FontChoice::default());
    }
}
