//! The blog's logo and page icon: file checks, storage and lookup.
//!
//! Files are checked by their bytes (magic number and header dimensions),
//! never by name or by the type the browser sent, and stored as uploaded:
//! no decoding, resizing or cropping. SVG is refused (it can carry scripts).

use crate::services::ServiceError;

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
