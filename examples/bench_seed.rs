//! Fills an empty data folder with the benchmark dataset of
//! `docs/benchmarks.md` §3 (posts and tags; no images or HTML posts):
//! `cargo run --release --example bench_seed -- <DATA_DIR> [posts]`.
//! Then serve it with `DATA_DIR=<DATA_DIR> DEPLOY_MODE=local fpost serve`.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use featherpost::db;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users;

/// Test-only credentials; the dataset never holds anything real.
const USERNAME: &str = "admin@example.com";
const PASSWORD: &str = "correct horse battery staple";
const TAGS: usize = 50;

/// A post body of `paragraphs` paragraphs (about 60 words each), with a
/// heading every five.
fn doc(n: usize, paragraphs: usize) -> String {
    let words = "Featherpost giữ mọi thứ nhỏ gọn: một tệp SQLite, một thư mục dữ liệu \
                 và một tiến trình. Bài viết này là dữ liệu mẫu để đo hiệu năng, \
                 with some English words mixed in so the search index has both \
                 languages to work on, and enough text to look like a real post.";
    let mut content = Vec::new();
    for p in 0..paragraphs {
        if p % 5 == 0 {
            content.push(serde_json::json!({"type": "heading", "attrs": {"level": 2},
                "content": [{"type": "text", "text": format!("Phần {} của bài {n}", p / 5 + 1)}]}));
        }
        content.push(serde_json::json!({"type": "paragraph",
            "content": [{"type": "text", "text": format!("{words} ({n}.{p})")}]}));
    }
    serde_json::json!({"type": "doc", "content": content}).to_string()
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let Some(dir) = args.next().map(PathBuf::from) else {
        bail!("usage: bench_seed <DATA_DIR> [posts]");
    };
    let count: usize = match args.next() {
        Some(n) => n
            .to_string_lossy()
            .parse()
            .context("posts must be a number")?,
        None => 1000,
    };
    let database = dir.join("featherpost.db");
    if database.exists() {
        bail!("{} exists; seed an empty folder", database.display());
    }
    std::fs::create_dir_all(&dir)?;
    let db = db::open(&database, &dir.join("backups")).await?;

    users::create_or_reset_admin(&db, USERNAME, "Admin", PASSWORD).await?;
    let admin = repo::users::find_by_username(&db.read, USERNAME)
        .await?
        .context("admin not found")?;

    let tags: Vec<String> = (1..=TAGS).map(|t| format!("chủ đề {t}")).collect();
    for n in 1..=count {
        // Mixed lengths: 3 to 60 paragraphs (about 200 to 3 600 words).
        let paragraphs = 3 + (n * 37) % 58;
        let picked: Vec<&str> = (0..1 + n % 3)
            .map(|k| tags[(n * 7 + k * 13) % TAGS].as_str())
            .collect();
        let title = format!("Bài viết mẫu số {n}");
        let slug = format!("bai-mau-{n}");
        let id = posts::create_with(
            &db,
            &admin,
            &Draft {
                title: &title,
                summary: "",
                slug: Some(slug.as_str()),
                content_json: &doc(n, paragraphs),
                tags: &picked,
                cover_media_id: None,
            },
        )
        .await?;
        posts::publish(&db, &admin, id).await?;
    }
    db.write.close().await;
    db.read.close().await;
    println!("{count} posts in {}", database.display());
    Ok(())
}
