//! The blog's logo, page icon and cover image: file checks, storage and
//! lookup, and which part of the cover stays in view.
//!
//! Files are checked by their bytes (magic number and header dimensions),
//! never by name or by the type the browser sent, and stored as uploaded:
//! no decoding, resizing or cropping. SVG is refused (it can carry scripts).

use crate::security::permissions::Perm;
use crate::services::access;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::repo;
use crate::services::ServiceError;
use crate::services::images::{self, file_name};
use crate::services::users::User;

pub use crate::services::images::{ImageFormat, dimensions};

/// Largest accepted logo or icon, in bytes (2 MB).
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
/// Largest accepted cover, in bytes (5 MB): a wide photo.
pub const COVER_MAX_BYTES: usize = 5 * 1024 * 1024;
/// Smallest logo side, in pixels.
const LOGO_MIN_SIDE: u32 = 16;
/// Smallest icon side: Apple's home-screen icon is 180 × 180.
const ICON_MIN_SIDE: u32 = 180;
/// Largest side of a logo or an icon, in pixels.
const MAX_SIDE: u32 = 4096;
/// Smallest cover width, in pixels.
const COVER_MIN_WIDTH: u32 = 1200;
/// Largest cover side, in pixels.
const COVER_MAX_SIDE: u32 = 8192;
/// The setting that holds [`CoverPosition`].
const COVER_POSITION_KEY: &str = "site_cover_position";

/// Which site image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    /// Shown before the blog name in the header.
    Logo,
    /// The page icon: browser tab, bookmarks, home screen.
    Icon,
    /// A wide image at the top of the front page, and its share image.
    Cover,
}

impl ImageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Logo => "logo",
            Self::Icon => "icon",
            Self::Cover => "cover",
        }
    }

    /// Largest accepted file of this kind, in bytes.
    pub fn max_bytes(&self) -> usize {
        match self {
            Self::Logo | Self::Icon => MAX_BYTES,
            Self::Cover => COVER_MAX_BYTES,
        }
    }

    pub fn parse(s: &str) -> Option<ImageKind> {
        match s {
            "logo" => Some(Self::Logo),
            "icon" => Some(Self::Icon),
            "cover" => Some(Self::Cover),
            _ => None,
        }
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
    if bytes.len() > kind.max_bytes() {
        return Err(bad(match kind {
            ImageKind::Cover => "error.cover_too_large",
            _ => "error.image_too_large",
        }));
    }
    // GIF is a media format only: never a logo, an icon or a cover.
    let format = match images::sniff(bytes) {
        Some(f @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Webp)) => f,
        Some(ImageFormat::Ico) if kind == ImageKind::Icon => ImageFormat::Ico,
        _ => return Err(bad("error.image_type")),
    };
    let (width, height) = dimensions(bytes).ok_or(bad("error.image_type"))?;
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
        ImageKind::Cover => {
            if !(COVER_MIN_WIDTH..=COVER_MAX_SIDE).contains(&width) || height > COVER_MAX_SIDE {
                return Err(bad("error.image_dimensions"));
            }
            if height >= width {
                return Err(bad("error.cover_not_landscape"));
            }
        }
    }
    Ok(Checked {
        format,
        width,
        height,
    })
}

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
    pub cover: Option<SiteImage>,
    /// Which part of the cover stays in view when its frame crops it.
    pub cover_position: CoverPosition,
}

/// Which part of the cover stays in view when the frame it is shown in is
/// lower than the image: the top, the middle or the bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoverPosition {
    Top,
    #[default]
    Center,
    Bottom,
}

impl CoverPosition {
    pub const ALL: [CoverPosition; 3] = [Self::Top, Self::Center, Self::Bottom];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Center => "center",
            Self::Bottom => "bottom",
        }
    }

    pub fn parse(s: &str) -> Option<CoverPosition> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// The stored logo, icon and cover (metadata only) and the cover position.
pub async fn branding(db: &Db) -> Result<Branding, ServiceError> {
    let mut out = Branding::default();
    for meta in repo::site_images::all_meta(&db.read).await? {
        let Some(image) = from_meta(meta) else {
            continue;
        };
        match image.kind {
            ImageKind::Logo => out.logo = Some(image),
            ImageKind::Icon => out.icon = Some(image),
            ImageKind::Cover => out.cover = Some(image),
        }
    }
    out.cover_position = cover_position(db).await?;
    Ok(out)
}

/// The saved cover position; the middle when none is saved or the saved
/// value is unknown.
pub async fn cover_position(db: &Db) -> Result<CoverPosition, ServiceError> {
    let saved: Option<String> = repo::settings::get(&db.read, COVER_POSITION_KEY).await?;
    Ok(saved
        .as_deref()
        .and_then(CoverPosition::parse)
        .unwrap_or_default())
}

/// Save which part of the cover stays in view; recorded in the audit log
/// when it changes. Kept when the cover is replaced or removed.
pub async fn set_cover_position(
    db: &Db,
    actor: &User,
    position: CoverPosition,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    if cover_position(db).await? == position {
        return Ok(());
    }
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::settings::set(&mut *tx, COVER_POSITION_KEY, position.as_str()).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "settings.cover",
        Some("site_image:cover"),
        &json!({ "action": "position", "position": position.as_str() }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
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
    access::require(actor, Perm::BlogManage)?;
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
    access::require(actor, Perm::BlogManage)?;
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
        ImageKind::Cover => "settings.cover",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::ServiceError;
    use crate::services::images::fixtures::*;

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
    fn cover_must_be_wide_and_landscape() {
        assert_eq!(
            dims(ImageKind::Cover, &jpeg(2400, 1200)),
            (ImageFormat::Jpeg, 2400, 1200)
        );
        assert_eq!(dims(ImageKind::Cover, &webp(1200, 400)).1, 1200);
        assert_eq!(
            err(ImageKind::Cover, &png(1199, 400)),
            "error.image_dimensions"
        );
        assert_eq!(
            err(ImageKind::Cover, &png(8193, 1000)),
            "error.image_dimensions"
        );
        assert_eq!(
            err(ImageKind::Cover, &png(1600, 1600)),
            "error.cover_not_landscape"
        );
        assert_eq!(
            err(ImageKind::Cover, &png(1600, 2000)),
            "error.cover_not_landscape"
        );
        assert_eq!(err(ImageKind::Cover, &ico(&[256])), "error.image_type");
    }

    #[test]
    fn cover_allows_five_megabytes() {
        let mut big = jpeg(2400, 1200);
        big.resize(COVER_MAX_BYTES, 0);
        assert!(check(ImageKind::Cover, &big).is_ok());
        big.push(0);
        assert_eq!(err(ImageKind::Cover, &big), "error.cover_too_large");
    }

    #[test]
    fn cover_positions_round_trip() {
        for p in CoverPosition::ALL {
            assert_eq!(CoverPosition::parse(p.as_str()), Some(p));
        }
        assert_eq!(CoverPosition::parse("middle"), None);
        assert_eq!(CoverPosition::default(), CoverPosition::Center);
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
    use super::*;
    use crate::db::{self, Db};
    use crate::repo;
    use crate::services::images::fixtures::*;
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
    async fn only_blog_managers_change_the_cover() {
        let (_dir, db) = db::test_db().await;
        let mut editor = admin(&db).await;
        editor.role = "editor".to_string();
        let saved = save(&db, &editor, ImageKind::Cover, "c.jpg", &jpeg(2400, 1200)).await;
        assert!(matches!(saved, Err(ServiceError::NotFound)), "{saved:?}");
        let moved = set_cover_position(&db, &editor, CoverPosition::Top).await;
        assert!(matches!(moved, Err(ServiceError::NotFound)), "{moved:?}");
        let b = branding(&db).await.unwrap();
        assert!(b.cover.is_none());
        assert_eq!(b.cover_position, CoverPosition::Center);
        assert!(audit_rows(&db, "settings.cover").await.is_empty());
    }

    #[tokio::test]
    async fn cover_is_reported_with_its_position() {
        let (_dir, db) = db::test_db().await;
        let user = admin(&db).await;
        assert_eq!(
            branding(&db).await.unwrap().cover_position,
            CoverPosition::Center
        );
        save(&db, &user, ImageKind::Cover, "c.jpg", &jpeg(2400, 1200))
            .await
            .unwrap();
        set_cover_position(&db, &user, CoverPosition::Top)
            .await
            .unwrap();
        let b = branding(&db).await.unwrap();
        let cover = b.cover.unwrap();
        assert!(cover.url().starts_with("/site-image/cover-"));
        assert_eq!((cover.width, cover.height), (2400, 1200));
        assert_eq!(b.cover_position, CoverPosition::Top);
        assert!(b.logo.is_none() && b.icon.is_none());
        let rows = audit_rows(&db, "settings.cover").await;
        assert_eq!(rows.len(), 2);
        assert!(rows[1].contains(r#""position":"top""#), "{}", rows[1]);
        // The same position again records nothing.
        set_cover_position(&db, &user, CoverPosition::Top)
            .await
            .unwrap();
        assert_eq!(audit_rows(&db, "settings.cover").await.len(), 2);
        // Removing the cover keeps the position for the next one.
        remove(&db, &user, ImageKind::Cover).await.unwrap();
        let b = branding(&db).await.unwrap();
        assert!(b.cover.is_none());
        assert_eq!(b.cover_position, CoverPosition::Top);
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
