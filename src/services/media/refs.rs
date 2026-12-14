//! The posts that use each image (`post_media`): the media URLs in a
//! post's content, and its references.

use serde_json::Value;
use sqlx::SqliteConnection;

use super::parse_media_url;
use crate::repo;

/// The stored paths of the media URLs in a TipTap document: image `src`
/// and link `href` values that are exactly a media URL, without
/// duplicates, in order of first use. Invalid JSON has none.
pub(crate) fn media_paths(content_json: &str) -> Vec<String> {
    fn walk(node: &Value, out: &mut Vec<String>) {
        let attr = |v: &Value, name: &str| -> Option<String> {
            let value = v.get("attrs")?.get(name)?.as_str()?.trim();
            parse_media_url(value).map(str::to_string)
        };
        if node.get("type").and_then(Value::as_str) == Some("image") {
            out.extend(attr(node, "src"));
        }
        for mark in node
            .get("marks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if mark.get("type").and_then(Value::as_str) == Some("link") {
                out.extend(attr(mark, "href"));
            }
        }
        for child in node
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            walk(child, out);
        }
    }
    let Ok(root) = serde_json::from_str::<Value>(content_json) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    walk(&root, &mut found);
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert(p.clone()));
    found
}

/// Record the media `content_json` uses for post `post_id` (stored media
/// only; unknown paths are ignored). References are never removed here.
pub(crate) async fn sync_refs(
    tx: &mut SqliteConnection,
    post_id: i64,
    content_json: &str,
) -> anyhow::Result<()> {
    let paths = media_paths(content_json);
    if paths.is_empty() {
        return Ok(());
    }
    repo::media::add_refs(tx, post_id, &paths).await
}

/// Record again, from scratch, the media post `post_id` uses: the images
/// and links of every revision it still has (the autosave included) plus
/// its cover. References only older revisions or a former cover held go;
/// the images themselves stay (the "Unused images" tool offers them).
pub(crate) async fn recompute_refs(tx: &mut SqliteConnection, post_id: i64) -> anyhow::Result<()> {
    repo::media::clear_refs(tx, post_id).await?;
    let mut paths = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for content in repo::revisions::contents(tx, post_id).await? {
        for path in media_paths(&content) {
            if seen.insert(path.clone()) {
                paths.push(path);
            }
        }
    }
    repo::media::add_refs(tx, post_id, &paths).await?;
    if let Some(cover) = repo::posts::find(&mut *tx, post_id)
        .await?
        .and_then(|post| post.cover_media_id)
    {
        repo::media::add_ref(&mut *tx, post_id, cover).await?;
    }
    Ok(())
}

/// Inside a purge, before the post row is deleted: drop the post's
/// references and delete the media rows no other post uses. Returns their
/// paths; remove the files with [`remove_files`](super::files::remove_files) after the commit.
pub(crate) async fn release_for_purge(
    tx: &mut SqliteConnection,
    post_id: i64,
) -> anyhow::Result<Vec<String>> {
    repo::media::release_post(tx, post_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::media::variant_path;

    #[test]
    fn finds_media_urls_in_images_and_links() {
        let a = format!("aa/aa{}.png", "1".repeat(62));
        let b = format!("bb/bb{}.webp", "2".repeat(62));
        let json = serde_json::json!({"type": "doc", "content": [
            {"type": "image", "attrs": {"src": format!("/media/{a}")}},
            {"type": "image", "attrs": {"src": "https://x.y/a.png"}},
            {"type": "image", "attrs": {"src": "/media/../x.png"}},
            {"type": "paragraph", "content": [
                {"type": "text", "text": "x", "marks": [
                    {"type": "bold"},
                    {"type": "link", "attrs": {"href": format!(" /media/{b} ")}}
                ]},
                {"type": "text", "text": "y", "marks": [
                    {"type": "link", "attrs": {"href": format!("/media/{a}")}}
                ]}
            ]},
            // Variants are not content URLs.
            {"type": "image", "attrs": {"src": format!("/media/{}", variant_path(&a, 640))}},
            // Only image `src` counts, not other nodes' attributes.
            {"type": "embed", "attrs": {"src": format!("/media/{b}")}}
        ]})
        .to_string();
        assert_eq!(media_paths(&json), [a, b]);
        assert!(media_paths("{").is_empty());
    }
}
