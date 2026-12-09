//! The blog's logo and page icon: file checks, storage and lookup.
//!
//! Files are checked by their bytes (magic number and header dimensions),
//! never by name or by the type the browser sent, and stored as uploaded:
//! no decoding, resizing or cropping. SVG is refused (it can carry scripts).

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::repo;
use crate::services::ServiceError;
use crate::services::users::User;

/// Largest accepted file, in bytes (2 MB).
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
/// Smallest logo side, in pixels.
const LOGO_MIN_SIDE: u32 = 16;
/// Smallest icon side: Apple's home-screen icon is 180 × 180.
const ICON_MIN_SIDE: u32 = 180;
/// Largest side of either image, in pixels.
const MAX_SIDE: u32 = 4096;

/// Which site image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    /// Shown before the blog name in the header.
    Logo,
    /// The page icon: browser tab, bookmarks, home screen.
    Icon,
}

impl ImageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Logo => "logo",
            Self::Icon => "icon",
        }
    }

    pub fn parse(s: &str) -> Option<ImageKind> {
        match s {
            "logo" => Some(Self::Logo),
            "icon" => Some(Self::Icon),
            _ => None,
        }
    }
}

/// An accepted image format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Ico,
}

impl ImageFormat {
    pub fn content_type(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Ico => "image/x-icon",
        }
    }

    pub fn ext(&self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Ico => "ico",
        }
    }

    /// The format stored under `content_type`.
    pub fn from_content_type(content_type: &str) -> Option<ImageFormat> {
        [Self::Png, Self::Jpeg, Self::Webp, Self::Ico]
            .into_iter()
            .find(|f| f.content_type() == content_type)
    }
}

/// What [`check`] found in an accepted file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checked {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
}

/// Check `bytes` as a `kind` image. Errors are `InvalidInput` with the
/// catalog key of the reason.
pub fn check(kind: ImageKind, bytes: &[u8]) -> Result<Checked, ServiceError> {
    let bad = ServiceError::InvalidInput;
    if bytes.len() > MAX_BYTES {
        return Err(bad("error.image_too_large"));
    }
    let format = match imagesize::image_type(bytes) {
        Ok(imagesize::ImageType::Png) => ImageFormat::Png,
        Ok(imagesize::ImageType::Jpeg) => ImageFormat::Jpeg,
        Ok(imagesize::ImageType::Webp) => ImageFormat::Webp,
        Ok(imagesize::ImageType::Ico) if kind == ImageKind::Icon => ImageFormat::Ico,
        _ => return Err(bad("error.image_type")),
    };
    let (width, height) = if format == ImageFormat::Ico {
        largest_ico_entry(bytes).ok_or(bad("error.image_type"))?
    } else {
        let size = imagesize::blob_size(bytes).map_err(|_| bad("error.image_type"))?;
        let side = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
        (side(size.width), side(size.height))
    };
    match kind {
        ImageKind::Logo => {
            let fits = |v: u32| (LOGO_MIN_SIDE..=MAX_SIDE).contains(&v);
            if !fits(width) || !fits(height) {
                return Err(bad("error.image_dimensions"));
            }
        }
        ImageKind::Icon => {
            if width != height {
                return Err(bad("error.icon_not_square"));
            }
            if width < ICON_MIN_SIDE {
                return Err(bad("error.icon_too_small"));
            }
            if width > MAX_SIDE {
                return Err(bad("error.image_dimensions"));
            }
        }
    }
    Ok(Checked {
        format,
        width,
        height,
    })
}

/// Longest stored original file name, in characters.
const MAX_NAME_CHARS: usize = 200;

/// A stored image, without its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteImage {
    pub kind: ImageKind,
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    /// SHA-256 of the bytes, lowercase hex.
    pub hash: String,
    pub original_name: String,
    /// Size in bytes.
    pub size: u64,
    pub updated_at: String,
}

impl SiteImage {
    /// Where the image is served; changes whenever the bytes change.
    pub fn url(&self) -> String {
        format!(
            "/site-image/{}-{}.{}",
            self.kind.as_str(),
            &self.hash[..16],
            self.format.ext()
        )
    }
}

/// The blog's images. `icon` is the uploaded icon only: the logo is never
/// used as the icon.
#[derive(Clone, Debug, Default)]
pub struct Branding {
    pub logo: Option<SiteImage>,
    pub icon: Option<SiteImage>,
}

/// The stored logo and icon (metadata only).
pub async fn branding(db: &Db) -> Result<Branding, ServiceError> {
    let mut out = Branding::default();
    for meta in repo::site_images::all_meta(&db.read).await? {
        let Some(image) = from_meta(meta) else {
            continue;
        };
        match image.kind {
            ImageKind::Logo => out.logo = Some(image),
            ImageKind::Icon => out.icon = Some(image),
        }
    }
    Ok(out)
}

fn from_meta(meta: repo::site_images::Meta) -> Option<SiteImage> {
    let kind = ImageKind::parse(&meta.kind)?;
    let format = ImageFormat::from_content_type(&meta.content_type)?;
    if meta.hash.len() < 16 {
        return None;
    }
    Some(SiteImage {
        kind,
        format,
        width: u32::try_from(meta.width).ok()?,
        height: u32::try_from(meta.height).ok()?,
        hash: meta.hash,
        original_name: meta.original_name,
        size: u64::try_from(meta.size).ok()?,
        updated_at: meta.updated_at,
    })
}

/// Check and store `bytes` as the `kind` image, replacing any; recorded in
/// the audit log.
pub async fn save(
    db: &Db,
    actor: &User,
    kind: ImageKind,
    original_name: &str,
    bytes: &[u8],
) -> Result<SiteImage, ServiceError> {
    let checked = check(kind, bytes)?;
    let name = file_name(original_name);
    let hash: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::site_images::upsert(
        &mut *tx,
        &repo::site_images::NewImage {
            kind: kind.as_str(),
            content_type: checked.format.content_type(),
            bytes,
            width: i64::from(checked.width),
            height: i64::from(checked.height),
            hash: &hash,
            original_name: &name,
        },
    )
    .await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        audit_action(kind),
        Some(&format!("site_image:{}", kind.as_str())),
        &json!({
            "action": "set",
            "name": name,
            "size": bytes.len(),
            "width": checked.width,
            "height": checked.height,
        }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(SiteImage {
        kind,
        format: checked.format,
        width: checked.width,
        height: checked.height,
        hash,
        original_name: name,
        size: bytes.len() as u64,
        updated_at: String::new(),
    })
}

/// Remove the `kind` image; recorded in the audit log when there was one.
pub async fn remove(db: &Db, actor: &User, kind: ImageKind) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    if repo::site_images::delete(&mut *tx, kind.as_str()).await? {
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            audit_action(kind),
            Some(&format!("site_image:{}", kind.as_str())),
            &json!({ "action": "remove" }),
        )
        .await?;
    }
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// The bytes of the `kind` image when its hash starts with `hash16`.
pub async fn bytes(
    db: &Db,
    kind: ImageKind,
    hash16: &str,
) -> Result<Option<(ImageFormat, Vec<u8>)>, ServiceError> {
    let Some((content_type, hash, data)) =
        repo::site_images::get_bytes(&db.read, kind.as_str()).await?
    else {
        return Ok(None);
    };
    if hash16.len() != 16 || !hash.starts_with(hash16) {
        return Ok(None);
    }
    Ok(ImageFormat::from_content_type(&content_type).map(|f| (f, data)))
}

fn audit_action(kind: ImageKind) -> &'static str {
    match kind {
        ImageKind::Logo => "settings.logo",
        ImageKind::Icon => "settings.icon",
    }
}

/// The last path part of an uploaded name, trimmed and cut to
/// [`MAX_NAME_CHARS`]; `"image"` when nothing is left.
fn file_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    let cut: String = last
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    if cut.trim().is_empty() {
        "image".to_string()
    } else {
        cut
    }
}

/// Width and height of an image, for messages; `None` when the header
/// cannot be read.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if matches!(imagesize::image_type(bytes), Ok(imagesize::ImageType::Ico)) {
        return largest_ico_entry(bytes);
    }
    let size = imagesize::blob_size(bytes).ok()?;
    Some((
        u32::try_from(size.width).ok()?,
        u32::try_from(size.height).ok()?,
    ))
}

/// The largest square entry of an ICO directory (a side byte of 0 means
/// 256). `None` when the directory is cut short or has no square entry.
fn largest_ico_entry(bytes: &[u8]) -> Option<(u32, u32)> {
    let count = usize::from(u16::from_le_bytes([*bytes.get(4)?, *bytes.get(5)?]));
    let side = |b: u8| if b == 0 { 256 } else { u32::from(b) };
    let mut best: Option<u32> = None;
    for i in 0..count {
        let entry = bytes.get(6 + 16 * i..6 + 16 * i + 16)?;
        let (w, h) = (side(entry[0]), side(entry[1]));
        if w == h && best.is_none_or(|b| w > b) {
            best = Some(w);
        }
    }
    best.map(|s| (s, s))
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Tiny image headers for tests: enough bytes for the format and size.

    pub fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    pub fn jpeg(w: u16, h: u16) -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08];
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9]);
        b
    }

    pub fn webp(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"RIFF\x1a\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00".to_vec();
        b.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        b.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        b
    }

    /// An ICO directory with one square entry per side (256 is stored as 0).
    pub fn ico(sides: &[u32]) -> Vec<u8> {
        let mut b = vec![0, 0, 1, 0];
        b.extend_from_slice(&(sides.len() as u16).to_le_bytes());
        for (i, &s) in sides.iter().enumerate() {
            let v = if s >= 256 { 0 } else { s as u8 };
            b.extend_from_slice(&[v, v, 0, 0, 1, 0, 32, 0]);
            b.extend_from_slice(&40u32.to_le_bytes());
            b.extend_from_slice(&((6 + 16 * sides.len() + 40 * i) as u32).to_le_bytes());
        }
        b.resize(b.len() + 40 * sides.len(), 0);
        b
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use crate::services::ServiceError;

    fn err(kind: ImageKind, bytes: &[u8]) -> &'static str {
        match check(kind, bytes) {
            Err(ServiceError::InvalidInput(key)) => key,
            other => panic!(
                "expected InvalidInput, got {:?}",
                other.map(|c| (c.width, c.height))
            ),
        }
    }

    fn dims(kind: ImageKind, bytes: &[u8]) -> (ImageFormat, u32, u32) {
        let c = check(kind, bytes).unwrap_or_else(|e| panic!("{e}"));
        (c.format, c.width, c.height)
    }

    #[test]
    fn logo_accepts_png_jpeg_webp() {
        assert_eq!(
            dims(ImageKind::Logo, &png(200, 50)),
            (ImageFormat::Png, 200, 50)
        );
        assert_eq!(
            dims(ImageKind::Logo, &jpeg(200, 50)),
            (ImageFormat::Jpeg, 200, 50)
        );
        assert_eq!(
            dims(ImageKind::Logo, &webp(200, 50)),
            (ImageFormat::Webp, 200, 50)
        );
    }

    #[test]
    fn logo_refuses_ico_svg_and_html() {
        assert_eq!(err(ImageKind::Logo, &ico(&[256])), "error.image_type");
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
        assert_eq!(err(ImageKind::Logo, svg), "error.image_type");
        assert_eq!(
            err(ImageKind::Logo, b"<!doctype html><title>x</title>"),
            "error.image_type"
        );
        assert_eq!(err(ImageKind::Logo, b""), "error.image_type");
    }

    #[test]
    fn logo_side_limits() {
        assert_eq!(err(ImageKind::Logo, &png(15, 40)), "error.image_dimensions");
        assert_eq!(
            err(ImageKind::Logo, &png(4097, 40)),
            "error.image_dimensions"
        );
        assert_eq!(dims(ImageKind::Logo, &png(16, 16)).1, 16);
        assert_eq!(dims(ImageKind::Logo, &png(4096, 4096)).1, 4096);
    }

    #[test]
    fn icon_must_be_square() {
        assert_eq!(
            err(ImageKind::Icon, &png(800, 600)),
            "error.icon_not_square"
        );
    }

    #[test]
    fn icon_minimum_180() {
        assert_eq!(err(ImageKind::Icon, &png(179, 179)), "error.icon_too_small");
        assert_eq!(
            dims(ImageKind::Icon, &png(180, 180)),
            (ImageFormat::Png, 180, 180)
        );
        assert_eq!(
            dims(ImageKind::Icon, &ico(&[16, 32, 256])),
            (ImageFormat::Ico, 256, 256)
        );
        assert_eq!(err(ImageKind::Icon, &ico(&[48])), "error.icon_too_small");
        assert_eq!(
            err(ImageKind::Icon, &png(4097, 4097)),
            "error.image_dimensions"
        );
    }

    #[test]
    fn too_many_bytes() {
        let mut big = png(200, 50);
        big.resize(MAX_BYTES + 1, 0);
        assert_eq!(err(ImageKind::Logo, &big), "error.image_too_large");
        big.truncate(MAX_BYTES);
        assert!(check(ImageKind::Logo, &big).is_ok());
    }
}

#[cfg(test)]
mod store_tests {
    use super::fixtures::*;
    use super::*;
    use crate::db::{self, Db};
    use crate::repo;
    use crate::services::users::User;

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

    async fn audit_rows(db: &Db, action: &str) -> Vec<String> {
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = ? ORDER BY id")
            .bind(action)
            .fetch_all(&db.read)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn save_then_branding_reports_logo() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        let saved = save(&db, &user, ImageKind::Logo, "logo.png", &png(200, 50))
            .await
            .unwrap();
        let b = branding(&db).await.unwrap();
        let logo = b.logo.unwrap();
        assert_eq!(
            (logo.width, logo.height, logo.format),
            (200, 50, ImageFormat::Png)
        );
        assert_eq!(logo.original_name, "logo.png");
        assert_eq!(logo.size, png(200, 50).len() as u64);
        assert_eq!(logo.url(), saved.url());
        assert!(logo.url().starts_with("/site-image/logo-"));
        assert!(logo.url().ends_with(".png"));
        assert_eq!(
            logo.url().len(),
            "/site-image/logo-".len() + 16 + ".png".len()
        );
        assert!(b.icon.is_none());
        let rows = audit_rows(&db, "settings.logo").await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains(r#""action":"set""#), "{}", rows[0]);
    }

    #[tokio::test]
    async fn square_logo_is_not_the_icon() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        save(&db, &user, ImageKind::Logo, "l.png", &png(512, 512))
            .await
            .unwrap();
        assert!(branding(&db).await.unwrap().icon.is_none());
    }

    #[tokio::test]
    async fn own_icon_is_reported() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        save(&db, &user, ImageKind::Icon, "i.png", &png(180, 180))
            .await
            .unwrap();
        let icon = branding(&db).await.unwrap().icon.unwrap();
        assert_eq!(icon.kind, ImageKind::Icon);
        assert!(icon.url().starts_with("/site-image/icon-"));
    }

    #[tokio::test]
    async fn replacing_changes_the_url() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        let a = save(&db, &user, ImageKind::Logo, "a.png", &png(200, 50))
            .await
            .unwrap();
        let b = save(&db, &user, ImageKind::Logo, "b.jpg", &jpeg(100, 40))
            .await
            .unwrap();
        assert_ne!(a.url(), b.url());
        assert!(b.url().ends_with(".jpg"));
        assert_eq!(
            branding(&db).await.unwrap().logo.unwrap().original_name,
            "b.jpg"
        );
    }

    #[tokio::test]
    async fn remove_logo_clears_it_and_audits() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        save(&db, &user, ImageKind::Logo, "l.png", &png(200, 50))
            .await
            .unwrap();
        remove(&db, &user, ImageKind::Logo).await.unwrap();
        assert!(branding(&db).await.unwrap().logo.is_none());
        let rows = audit_rows(&db, "settings.logo").await;
        assert_eq!(rows.len(), 2);
        assert!(rows[1].contains(r#""action":"remove""#), "{}", rows[1]);
        // Removing what is not there is fine and records nothing.
        remove(&db, &user, ImageKind::Logo).await.unwrap();
        assert_eq!(audit_rows(&db, "settings.logo").await.len(), 2);
    }

    #[tokio::test]
    async fn bytes_requires_matching_hash() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        let data = png(200, 50);
        let saved = save(&db, &user, ImageKind::Logo, "l.png", &data)
            .await
            .unwrap();
        let hash16 = &saved.hash[..16];
        let (format, got) = bytes(&db, ImageKind::Logo, hash16).await.unwrap().unwrap();
        assert_eq!((format, got), (ImageFormat::Png, data));
        assert!(
            bytes(&db, ImageKind::Logo, "0000000000000000")
                .await
                .unwrap()
                .is_none()
        );
        assert!(bytes(&db, ImageKind::Icon, hash16).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn bad_file_stores_nothing() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        let err = save(
            &db,
            &user,
            ImageKind::Logo,
            "logo.png",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ServiceError::InvalidInput("error.image_type")),
            "{err:?}"
        );
        assert!(branding(&db).await.unwrap().logo.is_none());
        assert!(audit_rows(&db, "settings.logo").await.is_empty());
    }

    #[tokio::test]
    async fn name_is_reduced() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        let saved = save(
            &db,
            &user,
            ImageKind::Logo,
            "../../a/b\\logo.png",
            &png(20, 20),
        )
        .await
        .unwrap();
        assert_eq!(saved.original_name, "logo.png");
        let saved = save(&db, &user, ImageKind::Logo, "  ", &png(20, 20))
            .await
            .unwrap();
        assert_eq!(saved.original_name, "image");
        let long = format!("{}.png", "x".repeat(300));
        let saved = save(&db, &user, ImageKind::Logo, &long, &png(20, 20))
            .await
            .unwrap();
        assert_eq!(saved.original_name.chars().count(), 200);
    }
}
