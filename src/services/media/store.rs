//! Storing an image file: hashed, cleaned of its metadata, linked into
//! place, and its `media` row.

use std::io::{Read, Write};
use std::path::Path;

use anyhow::Context;
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;

use super::{Checked, IMAGE_MAX, ImageFormat};
use crate::repo;
use crate::services::image_clean;
use crate::services::images::file_name;
use crate::services::staging;
use crate::services::users::User;

/// A file in the media store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stored {
    /// SHA-256 of the uploaded bytes, lowercase hex.
    pub sha256: String,
    /// `aa/<sha256>.<ext>` below the media folder.
    pub path: String,
    /// Size in bytes of the stored (cleaned) file.
    pub size: u64,
    /// `false` when the same bytes were already stored (nothing written).
    pub created_file: bool,
    /// A JPEG shown turned a quarter (Exif orientation 5 to 8): its
    /// displayed width is its stored height.
    pub turned: bool,
}

/// Copy `source` into the media store as a `format` file, hashing while
/// copying: to `media/.tmp-<random>/` first, cleaned of its metadata
/// there, then linked to its final path unless a file is already there
/// (then the copy is dropped). An existing file is never overwritten. A
/// file whose blocks cannot be parsed is refused (`cannot clean`).
/// Blocking: call it on a blocking thread. A caller that fails after this
/// may remove the file only when `created_file` is true.
pub(crate) fn store_file(
    media_dir: &Path,
    source: &Path,
    format: ImageFormat,
) -> anyhow::Result<Stored> {
    let uploaded = read_image_file(source)?;
    store_bytes(media_dir, uploaded, format)
        .with_context(|| format!("cannot store {}", source.display()))
}

/// [`store_file`] for bytes already read (with [`read_image_file`]): they
/// are dropped as soon as their cleaned copy exists, so at most the two
/// are held at once. Blocking.
pub(crate) fn store_bytes(
    media_dir: &Path,
    uploaded: Vec<u8>,
    format: ImageFormat,
) -> anyhow::Result<Stored> {
    let tmp = staging::temp_dir_in(media_dir);
    std::fs::create_dir_all(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
    let result = copy_into_place(media_dir, &tmp, uploaded, format);
    staging::remove_dir(&tmp);
    result
}

/// The bytes of an image file, at most [`IMAGE_MAX`], in one buffer sized
/// from the file's length (no doubling while it grows). Blocking.
pub(crate) fn read_image_file(source: &Path) -> anyhow::Result<Vec<u8>> {
    let input =
        std::fs::File::open(source).with_context(|| format!("cannot open {}", source.display()))?;
    let len = input
        .metadata()
        .with_context(|| format!("cannot read {}", source.display()))?
        .len();
    anyhow::ensure!(
        len <= IMAGE_MAX,
        "{} is over the image limit",
        source.display()
    );
    let mut bytes = Vec::with_capacity(usize::try_from(len)?);
    // One byte past the limit tells a file that grew since from one that
    // is exactly at it.
    input
        .take(IMAGE_MAX + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", source.display()))?;
    anyhow::ensure!(
        bytes.len() as u64 <= IMAGE_MAX,
        "{} grew past the image limit",
        source.display()
    );
    Ok(bytes)
}

fn copy_into_place(
    media_dir: &Path,
    tmp: &Path,
    uploaded: Vec<u8>,
    format: ImageFormat,
) -> anyhow::Result<Stored> {
    let staged = tmp.join("file");
    // The hash of the uploaded bytes names the file, which holds them
    // without their metadata.
    let sha256: String = Sha256::digest(&uploaded)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let cleaned = image_clean::clean(format, &uploaded).context("cannot clean the image")?;
    drop(uploaded);
    let turned = is_turned(format, &cleaned);
    let mut output = std::fs::File::create(&staged)
        .with_context(|| format!("cannot create {}", staged.display()))?;
    output
        .write_all(&cleaned)
        .and_then(|()| output.sync_all())
        .with_context(|| format!("cannot write {}", staged.display()))?;
    drop(output);
    let size = cleaned.len() as u64;
    drop(cleaned);
    let path = format!("{}/{sha256}.{}", &sha256[..2], format.ext());
    let target = media_dir.join(&path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    // A hard link fails when the target exists, so two stores of the same
    // bytes at once cannot overwrite each other.
    let created_file = match std::fs::hard_link(&staged, &target) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => false,
        // A file system without hard links: check, then rename.
        Err(_) if target.exists() => false,
        Err(_) => {
            std::fs::rename(&staged, &target)
                .with_context(|| format!("cannot move a file to {}", target.display()))?;
            true
        }
    };
    Ok(Stored {
        sha256,
        path,
        size,
        created_file,
        turned,
    })
}

/// Whether a `format` file is shown turned a quarter: a JPEG with Exif
/// orientation 5 to 8.
pub(crate) fn is_turned(format: ImageFormat, bytes: &[u8]) -> bool {
    format == ImageFormat::Jpeg
        && image_clean::jpeg_orientation(bytes).is_some_and(|o| (5..=8).contains(&o))
}

/// Insert the media row of a stored file, or find the row of the same
/// bytes (which is kept as it is); returns its ID. The row holds the
/// displayed size (swapped for a turned JPEG) and is marked clean.
pub(crate) async fn upsert(
    tx: &mut SqliteConnection,
    stored: &Stored,
    checked: &Checked,
    original_name: &str,
    actor: &User,
) -> anyhow::Result<i64> {
    let name = file_name(original_name);
    let (width, height) = if stored.turned {
        (checked.height, checked.width)
    } else {
        (checked.width, checked.height)
    };
    repo::media::insert_or_get(
        tx,
        &repo::media::NewMedia {
            sha256: &stored.sha256,
            path: &stored.path,
            mime: checked.format.content_type(),
            size_bytes: i64::try_from(stored.size).context("image size")?,
            width: i64::from(width),
            height: i64::from(height),
            original_name: &name,
            uploaded_by: Some(actor.id),
            clean: true,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::images::fixtures::*;
    use crate::services::media::{check_image, valid_media_path};

    #[test]
    fn storing_the_same_bytes_twice_keeps_one_file() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("media");
        let source = root.path().join("in.png");
        let bytes = png(5, 5);
        std::fs::write(&source, &bytes).unwrap();
        let first = store_file(&media, &source, ImageFormat::Png).unwrap();
        let sha: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(first.sha256, sha);
        assert_eq!(first.path, format!("{}/{sha}.png", &sha[..2]));
        assert_eq!(first.size, bytes.len() as u64);
        assert!(first.created_file);
        assert!(valid_media_path(&first.path));
        assert_eq!(std::fs::read(media.join(&first.path)).unwrap(), bytes);

        let again = root.path().join("again.png");
        std::fs::write(&again, &bytes).unwrap();
        let second = store_file(&media, &again, ImageFormat::Png).unwrap();
        assert_eq!(second.path, first.path);
        assert!(!second.created_file);
        // One file, no temporary folder left.
        let mut entries: Vec<_> = walk(&media);
        entries.sort();
        assert_eq!(entries, std::slice::from_ref(&first.path));
    }

    #[test]
    fn stored_files_lose_their_metadata_but_keep_the_upload_hash() {
        use crate::services::image_clean::{self, tests::all_metadata_jpeg};
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("media");
        let source = root.path().join("gps.jpg");
        let bytes = all_metadata_jpeg(false);
        std::fs::write(&source, &bytes).unwrap();
        let first = store_file(&media, &source, ImageFormat::Jpeg).unwrap();
        let sha: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(first.sha256, sha, "the hash of the uploaded bytes");
        assert_eq!(first.path, format!("{}/{sha}.jpg", &sha[..2]));
        assert!(first.created_file);
        let on_disk = std::fs::read(media.join(&first.path)).unwrap();
        assert_eq!(
            on_disk,
            image_clean::clean(ImageFormat::Jpeg, &bytes).unwrap()
        );
        assert!(!on_disk.windows(3).any(|w| w == b"GPS"));
        assert!(on_disk.len() < bytes.len());
        assert_eq!(first.size, on_disk.len() as u64, "the stored size");
        assert_eq!(image_clean::jpeg_orientation(&on_disk), Some(6));

        let second = store_file(&media, &source, ImageFormat::Jpeg).unwrap();
        assert_eq!(
            second,
            Stored {
                created_file: false,
                ..first.clone()
            }
        );
        assert_eq!(walk(&media), std::slice::from_ref(&first.path));
    }

    #[test]
    fn a_file_that_cannot_be_cleaned_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("media");
        let source = root.path().join("cut.jpg");
        // A valid header, then an APP1 segment longer than the file.
        let mut bytes = jpeg(5, 5);
        bytes.truncate(bytes.len() - 2);
        bytes.extend_from_slice(&[0xFF, 0xE1, 0xFF, 0xFF, b'E', b'x']);
        assert!(check_image("cut.jpg", &bytes, bytes.len() as u64).is_ok());
        std::fs::write(&source, &bytes).unwrap();
        let err = store_file(&media, &source, ImageFormat::Jpeg).unwrap_err();
        assert!(format!("{err:#}").contains("cannot clean"), "{err:#}");
        assert!(walk(&media).is_empty());
    }

    #[test]
    fn a_failed_store_leaves_nothing() {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("media");
        assert!(store_file(&media, &root.path().join("missing"), ImageFormat::Png).is_err());
        assert!(walk(&media).is_empty());
        // The source is read before the media folder is touched.
        assert_eq!(std::fs::read_dir(&media).map_or(0, Iterator::count), 0);
    }

    fn walk(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return out;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                for inner in walk(&path) {
                    let name = path.file_name().unwrap().to_string_lossy();
                    out.push(format!("{name}/{inner}"));
                }
            } else {
                out.push(path.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
        out
    }

    #[tokio::test]
    async fn upsert_keeps_one_row_per_content() {
        let (_dir, db) = crate::db::test_db().await;
        let id = repo::users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let user = repo::users::find_by_id(&db.read, id)
            .await
            .unwrap()
            .unwrap();
        let sha = format!("ab{}", "0".repeat(62));
        let stored = Stored {
            path: format!("ab/{sha}.png"),
            sha256: sha,
            size: 10,
            created_file: true,
            turned: false,
        };
        let checked = Checked {
            format: ImageFormat::Png,
            width: 3,
            height: 2,
        };
        let mut tx = db.write.begin().await.unwrap();
        let first = upsert(&mut tx, &stored, &checked, "dir/first.png", &user)
            .await
            .unwrap();
        let second = upsert(&mut tx, &stored, &checked, "second.png", &user)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(first, second);
        let row: (String, String, i64, i64, i64, String, Option<i64>) = sqlx::query_as(
            "SELECT path, mime, size_bytes, width, height, original_name, uploaded_by FROM media",
        )
        .fetch_one(&db.read)
        .await
        .unwrap();
        assert_eq!(
            row,
            (
                stored.path.clone(),
                "image/png".to_string(),
                10,
                3,
                2,
                "first.png".to_string(),
                Some(user.id)
            )
        );
    }

    /// A JPEG shown turned (orientation 5 to 8) is stored with its
    /// displayed size; the store reads the orientation of the cleaned file.
    #[tokio::test]
    async fn upsert_stores_the_displayed_size() {
        use crate::services::image_clean::tests::all_metadata_jpeg;
        let (dir, db) = crate::db::test_db().await;
        let id = repo::users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let user = repo::users::find_by_id(&db.read, id)
            .await
            .unwrap()
            .unwrap();
        let media = dir.path().join("media");
        let mut stored_ids = Vec::new();
        for (name, bytes) in [
            ("turned.jpg", all_metadata_jpeg(false)),
            ("plain.jpg", jpeg(8, 6)),
        ] {
            let source = dir.path().join(name);
            std::fs::write(&source, &bytes).unwrap();
            let stored = store_file(&media, &source, ImageFormat::Jpeg).unwrap();
            assert_eq!(stored.turned, name == "turned.jpg");
            let checked = check_image(name, &bytes, bytes.len() as u64).unwrap();
            assert_eq!((checked.width, checked.height), (8, 6));
            let mut tx = db.write.begin().await.unwrap();
            stored_ids.push(
                upsert(&mut tx, &stored, &checked, name, &user)
                    .await
                    .unwrap(),
            );
            tx.commit().await.unwrap();
        }
        let sizes: Vec<(i64, i64, i64)> =
            sqlx::query_as("SELECT width, height, clean FROM media ORDER BY id")
                .fetch_all(&db.read)
                .await
                .unwrap();
        assert_eq!(sizes, [(6, 8, 1), (8, 6, 1)]);
    }
}
