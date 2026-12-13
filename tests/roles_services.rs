//! The admin-only services refuse editors and authors on their own, with
//! no route layer in front: every call here goes straight to the service.

mod common;

use common::*;
use featherpost::services::backup::{self, BackupError, connect, export};
use featherpost::services::cleanup::{self, Tool};
use featherpost::services::site_images::{self, ImageKind};
use featherpost::services::users::User;
use featherpost::services::{ServiceError, alerts, fonts, settings, staging, themes, updates};

const ROLES: [&str; 2] = ["editor", "author"];

/// A signed-in member with `role`, in memory only: a refusal must come
/// before anything is written.
fn member(role: &str) -> User {
    User {
        id: 0,
        username: format!("{role}@example.com"),
        display_name: role.to_string(),
        password_hash: None,
        role: role.to_string(),
        locale: None,
        color_mode: "system".to_string(),
        disabled_at: None,
        last_login_at: None,
    }
}

fn refused<T: std::fmt::Debug>(what: &str, role: &str, result: Result<T, ServiceError>) {
    assert!(
        matches!(result, Err(ServiceError::NotFound)),
        "{what} as {role}: {result:?}"
    );
}

fn refused_backup<T: std::fmt::Debug>(what: &str, role: &str, result: Result<T, BackupError>) {
    assert!(
        matches!(result, Err(BackupError::NotFound)),
        "{what} as {role}: {result:?}"
    );
}

#[tokio::test]
async fn blog_and_themes_refuse_non_admins() {
    let app = app_with(&[]).await;
    let site = settings::SiteInput {
        title: "Mine",
        description: "",
        language: "en",
        timezone: "UTC",
    };
    let font_choice = fonts::FontsInput {
        heading: "",
        body: "",
        scale: "",
    };
    let parts = app.state.theme_parts();
    for role in ROLES {
        let actor = member(role);
        refused(
            "save_site",
            role,
            settings::save_site(&app.db, &actor, &site).await,
        );
        refused(
            "fonts::save",
            role,
            fonts::save(&app.db, &actor, &font_choice).await,
        );
        refused(
            "site_images::save",
            role,
            site_images::save(&app.db, &actor, ImageKind::Logo, "logo.png", &png(64, 64)).await,
        );
        refused(
            "site_images::remove",
            role,
            site_images::remove(&app.db, &actor, ImageKind::Icon).await,
        );
        let zip = theme_zip("paper", "1.0.0");
        refused(
            "themes::install",
            role,
            themes::install(&parts, &actor, &zip, staging::upload_permit().await).await,
        );
        refused(
            "themes::activate",
            role,
            themes::activate(&parts, &actor, "default").await,
        );
        refused(
            "themes::delete",
            role,
            themes::delete(&parts, &actor, "paper@1.0.0").await,
        );
        refused(
            "themes::save_options",
            role,
            themes::save_options(&parts, &actor, &[]).await,
        );
        refused(
            "themes::check_previewable",
            role,
            themes::check_previewable(&parts, &actor, "default").await,
        );
    }
    // An administrator gets a link for an installed theme only.
    let admin = User {
        role: "admin".to_string(),
        ..member("admin")
    };
    themes::check_previewable(&parts, &admin, "default")
        .await
        .unwrap();
    refused(
        "themes::check_previewable unknown",
        "admin",
        themes::check_previewable(&parts, &admin, "paper@9.9.9").await,
    );
}

#[tokio::test]
async fn storage_refuses_non_admins() {
    let app = app_with(&[]).await;
    for role in ROLES {
        let actor = member(role);
        refused(
            "cleanup::start",
            role,
            cleanup::start(&app.state, &actor, Tool::Vacuum, vec!["db".into()]).await,
        );
        refused(
            "cleanup::preview",
            role,
            cleanup::preview(&app.state, &actor, Tool::Trash).await,
        );
    }
}

#[tokio::test]
async fn backup_refuses_non_admins() {
    let app = app_with(&[]).await;
    let parts = app.state.backup_parts();
    let input = backup::SettingsInput {
        destination: "",
        every_hours: "6",
        start: "03:00",
        keep: "30",
    };
    for role in ROLES {
        let actor = member(role);
        refused(
            "backup::save_settings",
            role,
            backup::save_settings(&parts, &actor, &input).await,
        );
        refused(
            "backup::history",
            role,
            backup::history(&app.db, &actor, 1).await,
        );
        refused(
            "connect::request_run",
            role,
            connect::request_run(&parts, &app.state.limiter, &actor).await,
        );
        refused(
            "connect::disconnect",
            role,
            connect::disconnect(&parts, &actor).await,
        );
        refused_backup(
            "connect::finish_connect",
            role,
            connect::finish_connect(
                &parts,
                &actor,
                "code",
                "verifier",
                "https://example.com/cb",
                jiff::Timestamp::now(),
            )
            .await,
        );
    }
}

#[tokio::test]
async fn export_refuses_non_admins() {
    let app = app_with(&[]).await;
    for role in ROLES {
        let actor = member(role);
        let result = export::begin(&app.state.backup_parts(), &actor).await;
        refused_backup("export::begin", role, result.map(|_| ()));
    }
}

#[tokio::test]
async fn settings_refuse_non_admins() {
    let app = app_with(&[]).await;
    let input = alerts::AlertsInput {
        email_enabled: false,
        email_to: "",
        telegram_enabled: false,
        telegram_chat: "",
        telegram_thread: "",
        email_configured: false,
        telegram_configured: false,
    };
    for role in ROLES {
        let actor = member(role);
        refused(
            "alerts::save_alerts",
            role,
            alerts::save_alerts(&app.db, &actor, &input).await,
        );
        refused(
            "alerts::send_test",
            role,
            alerts::send_test(&app.state.notify_parts(), &app.state.limiter, &actor).await,
        );
        refused(
            "updates::set_enabled",
            role,
            updates::set_enabled(&app.db, &actor, false).await,
        );
    }
}
