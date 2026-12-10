//! Builds the database stored in `tests/fixtures/upgrade/` for a release:
//! `cargo run --example upgrade_fixture -- tests/fixtures/upgrade/v<version>.db`.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use featherpost::db;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::settings::{self, SiteInput};
use featherpost::services::users;

/// Test-only credentials; the fixture never holds anything real.
const USERNAME: &str = "admin@example.com";
const PASSWORD: &str = "correct horse battery staple";

fn doc(heading: &str, text: &str) -> String {
    serde_json::json!({"type": "doc", "content": [
        {"type": "heading", "attrs": {"level": 2},
         "content": [{"type": "text", "text": heading}]},
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
    .to_string()
}

#[tokio::main]
async fn main() -> Result<()> {
    let Some(out) = std::env::args_os().nth(1).map(PathBuf::from) else {
        bail!("usage: upgrade_fixture <out.db>");
    };
    if out.exists() {
        bail!("{} exists; fixtures are never overwritten", out.display());
    }
    let work = tempfile::tempdir()?;
    let db = db::open(
        &work.path().join("fixture.db"),
        &work.path().join("backups"),
    )
    .await?;

    users::create_or_reset_admin(&db, USERNAME, "Admin", PASSWORD).await?;
    let admin = repo::users::find_by_username(&db.read, USERNAME)
        .await?
        .context("admin not found")?;

    settings::save_site(
        &db,
        &admin,
        &SiteInput {
            title: "Upgrade fixture",
            description: "",
            language: "vi",
            timezone: "UTC",
        },
    )
    .await?;

    let content = doc("Mở đầu", "Nội dung bài viết.");
    let tags = ["Hà Nội", "rust"];
    let published = posts::create_with(
        &db,
        &admin,
        &Draft {
            title: "Xin chào",
            summary: "",
            slug: None,
            content_json: &content,
            tags: &tags,
            cover_media_id: None,
        },
    )
    .await?;
    posts::publish(&db, &admin, published).await?;

    for (title, state) in [
        ("Bản nháp", "draft"),
        ("Hẹn giờ", "scheduled"),
        ("Đã xóa", "trash"),
    ] {
        let id = posts::create_with(
            &db,
            &admin,
            &Draft {
                title,
                summary: "",
                slug: None,
                content_json: &doc("Tiêu đề", title),
                tags: &[],
                cover_media_id: None,
            },
        )
        .await?;
        match state {
            "scheduled" => {
                let at: jiff::Timestamp = "2099-01-01T00:00:00Z".parse()?;
                let now: jiff::Timestamp = "2026-12-09T00:00:00Z".parse()?;
                posts::schedule(&db, &admin, id, at, now).await?;
            }
            "trash" => posts::trash(&db, &admin, id).await?,
            _ => {}
        }
    }

    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    sqlx::query("VACUUM INTO ?")
        .bind(out.to_string_lossy().into_owned())
        .execute(&db.write)
        .await
        .context("VACUUM INTO failed")?;
    Ok(())
}
