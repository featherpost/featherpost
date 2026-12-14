//! Checking an image before it is stored: its name, size, magic number
//! and dimensions.

use super::ImageFormat;
use crate::services::images;

/// Largest image, in bytes (20 MiB).
pub const IMAGE_MAX: u64 = 20 * 1024 * 1024;
/// Longest side, in pixels.
pub const MAX_SIDE: u32 = 16_384;
/// Most pixels (width × height).
pub const MAX_AREA: u64 = 100_000_000;
/// Most distinct images one import may store.
pub const MAX_IMAGES: usize = 500;

/// What [`check_image`] found in an accepted image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checked {
    /// PNG, JPEG, GIF or WebP; decides the stored extension.
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
}

/// Why an image is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ImageProblem {
    /// Not a PNG, JPEG, GIF or WebP name (SVG, AVIF, HEIC, BMP, TIFF, ICO…).
    #[error("unsupported image type")]
    UnsupportedType,
    /// The bytes are not the image the name says, the header cannot be
    /// read, or the dimensions are over the caps.
    #[error("invalid image")]
    Invalid,
    /// Over [`IMAGE_MAX`].
    #[error("image too large")]
    TooLarge,
}

impl ImageProblem {
    /// Stable code for reports: `unsupported_type`, `invalid`, `too_large`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnsupportedType => "unsupported_type",
            Self::Invalid => "invalid",
            Self::TooLarge => "too_large",
        }
    }
}

/// The format a file name's extension promises (any case), when it is
/// one the store accepts.
fn format_of_name(name: &str) -> Option<ImageFormat> {
    let (_, ext) = name.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

/// Check an image by its name, the start of its bytes and its full size.
/// `bytes_head` must hold the header (the whole file is always enough; a
/// JPEG's size can sit after large metadata blocks). Checks in order: the
/// name's extension (`UnsupportedType`), the size (`TooLarge`), then the
/// magic number against the extension and the dimensions (`Invalid`).
pub fn check_image(name: &str, bytes_head: &[u8], size: u64) -> Result<Checked, ImageProblem> {
    let promised = format_of_name(name).ok_or(ImageProblem::UnsupportedType)?;
    if size > IMAGE_MAX {
        return Err(ImageProblem::TooLarge);
    }
    if images::sniff(bytes_head) != Some(promised) {
        return Err(ImageProblem::Invalid);
    }
    let (width, height) = images::dimensions(bytes_head).ok_or(ImageProblem::Invalid)?;
    let fits = |side: u32| (1..=MAX_SIDE).contains(&side);
    if !fits(width) || !fits(height) || u64::from(width) * u64::from(height) > MAX_AREA {
        return Err(ImageProblem::Invalid);
    }
    Ok(Checked {
        format: promised,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::images::fixtures::*;

    #[test]
    fn accepts_png_jpeg_gif_webp_with_dimensions() {
        let ok = |name: &str, bytes: &[u8]| {
            check_image(name, bytes, bytes.len() as u64).map(|c| (c.format, c.width, c.height))
        };
        assert_eq!(ok("a.png", &png(30, 20)), Ok((ImageFormat::Png, 30, 20)));
        assert_eq!(ok("a.jpg", &jpeg(30, 20)), Ok((ImageFormat::Jpeg, 30, 20)));
        assert_eq!(
            ok("dir/A.JPEG", &jpeg(30, 20)),
            Ok((ImageFormat::Jpeg, 30, 20))
        );
        assert_eq!(ok("a.gif", &gif(30, 20)), Ok((ImageFormat::Gif, 30, 20)));
        assert_eq!(ok("a.webp", &webp(30, 20)), Ok((ImageFormat::Webp, 30, 20)));
        assert_eq!(
            ok("big.png", &png(MAX_SIDE, 6_000)),
            Ok((ImageFormat::Png, MAX_SIDE, 6_000))
        );
    }

    #[test]
    fn the_extension_must_agree_with_the_bytes() {
        let jpeg = jpeg(10, 10);
        assert_eq!(
            check_image("a.png", &jpeg, jpeg.len() as u64),
            Err(ImageProblem::Invalid)
        );
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
        assert_eq!(
            check_image("a.png", svg, svg.len() as u64),
            Err(ImageProblem::Invalid)
        );
        assert_eq!(check_image("a.gif", b"GIF8", 4), Err(ImageProblem::Invalid));
        assert_eq!(check_image("a.png", b"", 0), Err(ImageProblem::Invalid));
    }

    #[test]
    fn other_types_are_unsupported() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
        for name in [
            "a.svg", "a.SVG", "a.avif", "a.heic", "a.heif", "a.bmp", "a.tiff", "a.tif", "a.ico",
            "a.txt", "png", "a",
        ] {
            assert_eq!(
                check_image(name, svg, svg.len() as u64),
                Err(ImageProblem::UnsupportedType),
                "{name}"
            );
        }
        // Even with real PNG bytes: the name decides the type.
        let png = png(10, 10);
        assert_eq!(
            check_image("a.ico", &png, png.len() as u64),
            Err(ImageProblem::UnsupportedType)
        );
        assert_eq!(
            check_image("a.ico", &ico(&[16]), 100),
            Err(ImageProblem::UnsupportedType)
        );
    }

    #[test]
    fn dimension_caps() {
        let bad = |bytes: Vec<u8>| check_image("a.png", &bytes, bytes.len() as u64);
        assert_eq!(bad(png(MAX_SIDE + 1, 10)), Err(ImageProblem::Invalid));
        assert_eq!(bad(png(10, MAX_SIDE + 1)), Err(ImageProblem::Invalid));
        assert_eq!(bad(png(0, 10)), Err(ImageProblem::Invalid));
        // 10 001 × 10 000 is over 100 megapixels; 10 000 × 10 000 is not.
        assert_eq!(bad(png(10_001, 10_000)), Err(ImageProblem::Invalid));
        assert!(bad(png(10_000, 10_000)).is_ok());
    }

    #[test]
    fn size_cap() {
        let head = png(10, 10);
        assert_eq!(
            check_image("a.png", &head, IMAGE_MAX + 1),
            Err(ImageProblem::TooLarge)
        );
        assert!(check_image("a.png", &head, IMAGE_MAX).is_ok());
        assert_eq!(ImageProblem::TooLarge.as_str(), "too_large");
        assert_eq!(ImageProblem::Invalid.as_str(), "invalid");
        assert_eq!(ImageProblem::UnsupportedType.as_str(), "unsupported_type");
    }
}
