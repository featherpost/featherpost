//! Removing the files of media rows that are gone: each original and its
//! variants.

use std::path::Path;

use super::{VARIANT_WIDTHS, valid_media_path, variant_path};
use crate::repo;

/// [`remove_files`] for the paths that have no media row (checked now,
/// after the caller's commit): an import may have stored the same bytes
/// again in the meantime, and its row needs the file. A failed check
/// keeps the file.
///
/// The check and the unlink both happen while this holds the only write
/// connection, so no transaction can commit a row for one of the paths in
/// between: an import either commits first (the file is kept) or starts
/// after the unlink (its confirm finds the file gone and copies it again).
/// Call it only after the caller's own transaction has ended.
pub(crate) async fn remove_unused_files(db: &crate::db::Db, media_dir: &Path, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let mut conn = match db.write.acquire().await {
        Ok(conn) => conn,
        Err(err) => {
            tracing::warn!(error = %err, "keeping media files: cannot check them");
            return;
        }
    };
    let mut unused = Vec::with_capacity(paths.len());
    for path in paths {
        match repo::media::path_in_use(&mut *conn, &path).await {
            Ok(false) => unused.push(path),
            Ok(true) => tracing::info!(path, "keeping a media file used again"),
            Err(err) => tracing::warn!(path, error = %err, "keeping a media file: cannot check it"),
        }
    }
    remove_files(media_dir, unused).await;
    drop(conn);
}

/// The files of the stored file `path`: itself, then every variant it
/// may have (smallest first). None for a path of another form.
pub(crate) fn files_of(path: &str) -> Vec<String> {
    if !valid_media_path(path) {
        return Vec::new();
    }
    let mut files = vec![path.to_string()];
    files.extend(VARIANT_WIDTHS.iter().map(|&w| variant_path(path, w)));
    files
}

/// Remove the files of the stored files at `paths` (below `media_dir`):
/// each original and its variants ([`files_of`]). A missing file is fine;
/// any other failure is logged, never returned: the rows are already gone.
pub(crate) async fn remove_files(media_dir: &Path, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let media_dir = media_dir.to_path_buf();
    let removed = tokio::task::spawn_blocking(move || {
        for path in paths {
            let files = files_of(&path);
            if files.is_empty() {
                tracing::warn!(path, "not removing a media file with an unexpected path");
                continue;
            }
            for name in files {
                remove_one(&media_dir.join(name));
            }
        }
    })
    .await;
    if let Err(err) = removed {
        tracing::warn!(error = %err, "cannot remove media files");
    }
}

/// Remove `file`; a missing file is fine, any other failure is logged.
fn remove_one(file: &Path) {
    if let Err(err) = std::fs::remove_file(file)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(file = %file.display(), error = %err, "cannot remove a media file");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::images::fixtures::*;
    use crate::services::media::{ImageFormat, store_file};

    #[test]
    fn files_of_a_path_are_the_original_and_its_variants() {
        let sha = format!("ab{}", "0".repeat(62));
        assert_eq!(
            files_of(&format!("ab/{sha}.jpg")),
            [
                format!("ab/{sha}.jpg"),
                format!("ab/{sha}-640.webp"),
                format!("ab/{sha}-1280.webp"),
                format!("ab/{sha}-1920.webp"),
            ]
        );
        assert!(files_of("../x.png").is_empty());
    }

    /// After a purge commits, a file whose path has a media row again (an
    /// import stored the same bytes meanwhile) is kept.
    #[tokio::test]
    async fn files_with_a_row_are_not_removed() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::open(&root.path().join("db.sqlite"), &root.path().join("b"))
            .await
            .unwrap();
        let media_dir = root.path().join("media");
        let mut paths = Vec::new();
        for side in [4, 5] {
            let source = root.path().join(format!("{side}.png"));
            std::fs::write(&source, png(side, side)).unwrap();
            paths.push(store_file(&media_dir, &source, ImageFormat::Png).unwrap());
        }
        let mut conn = db.write.acquire().await.unwrap();
        repo::media::insert_or_get(
            &mut conn,
            &repo::media::NewMedia {
                sha256: &paths[0].sha256,
                path: &paths[0].path,
                mime: "image/png",
                size_bytes: 1,
                width: 4,
                height: 4,
                original_name: "4.png",
                uploaded_by: None,
                clean: true,
            },
        )
        .await
        .unwrap();
        drop(conn);
        remove_unused_files(
            &db,
            &media_dir,
            paths.iter().map(|p| p.path.clone()).collect(),
        )
        .await;
        assert!(media_dir.join(&paths[0].path).is_file());
        assert!(!media_dir.join(&paths[1].path).exists());
    }

    /// The check and the unlink happen under the write connection: while
    /// an import's transaction is open (it holds that connection), the
    /// removal waits, and once the transaction commits a row for the path
    /// the file is kept.
    #[tokio::test]
    async fn removal_waits_for_an_open_write_transaction() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::open(&root.path().join("db.sqlite"), &root.path().join("b"))
            .await
            .unwrap();
        let media_dir = root.path().join("media");
        let source = root.path().join("4.png");
        std::fs::write(&source, png(4, 4)).unwrap();
        let stored = store_file(&media_dir, &source, ImageFormat::Png).unwrap();

        // An import's transaction: the row is written but not committed yet.
        let mut tx = db.write.begin().await.unwrap();
        repo::media::insert_or_get(
            &mut tx,
            &repo::media::NewMedia {
                sha256: &stored.sha256,
                path: &stored.path,
                mime: "image/png",
                size_bytes: 1,
                width: 4,
                height: 4,
                original_name: "4.png",
                uploaded_by: None,
                clean: true,
            },
        )
        .await
        .unwrap();

        // A purge that committed just before now removes its unused files.
        let removal = tokio::spawn({
            let (db, media_dir, path) = (db.clone(), media_dir.clone(), stored.path.clone());
            async move { remove_unused_files(&db, &media_dir, vec![path]).await }
        });
        // Give a removal that does not wait for the write connection ample
        // time to see no committed row and unlink the file.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !removal.is_finished(),
            "the removal must wait for the write connection"
        );
        assert!(media_dir.join(&stored.path).is_file());

        tx.commit().await.unwrap();
        removal.await.unwrap();
        assert!(
            media_dir.join(&stored.path).is_file(),
            "a file whose row was committed meanwhile is kept"
        );
    }
}
