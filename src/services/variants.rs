//! WebP variants of a stored image: smaller copies (640, 1280 and 1920 px
//! wide, only those narrower than the picture) for `srcset`.
//!
//! [`make`] is pure and blocking: bytes in, encoded variants out. The
//! header is checked before anything is decoded: the pixel budget, then
//! animation (an animated GIF or WebP keeps its original only). The
//! decode runs under `image::Limits`; a JPEG's Exif orientation is applied
//! so the variants are upright.

use std::io::Cursor;

use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::metadata::Orientation;
use image::{DynamicImage, ImageReader, Limits, RgbImage, RgbaImage};

use crate::services::images::{self, ImageFormat};

/// The widths of the variants, smallest first; only those below the
/// picture's (upright) width are made.
pub(crate) const VARIANT_WIDTHS: [u32; 3] = [640, 1280, 1920];

/// The most pixels (width × height from the header) that are decoded.
pub(crate) const MAX_DECODE_PIXELS: u64 = 40_000_000;

/// The most memory one decode may allocate.
const MAX_DECODE_ALLOC: u64 = 192 * 1024 * 1024;

/// WebP lossy quality of the variants.
pub(crate) const WEBP_QUALITY: f32 = 80.0;

/// One encoded variant.
#[derive(Debug)]
pub(crate) struct Variant {
    pub w: u32,
    pub h: u32,
    pub bytes: Vec<u8>,
}

/// Why no variants are made; the original is then the only source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    /// An animated GIF or WebP.
    Animated,
    /// More than [`MAX_DECODE_PIXELS`].
    TooManyPixels,
    /// The header or the picture cannot be read (or encoded).
    Decode,
    /// The picture is 640 px wide or less.
    Small,
}

impl Skip {
    /// The reason as stored in `media.variant_error`.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Animated => "animated",
            Self::TooManyPixels => "too_many_pixels",
            Self::Decode => "decode",
            Self::Small => "small",
        }
    }
}

/// The WebP variants of `bytes` (a `format` file), ascending by width.
///
/// The resizing runs on the picture as stored and each variant is turned
/// upright afterwards, so a rotated copy of the full picture is never held
/// in memory (the result matches turning first, up to rounding).
pub(crate) fn make(format: ImageFormat, bytes: &[u8]) -> Result<Vec<Variant>, Skip> {
    let (w, h) = images::dimensions(bytes).ok_or(Skip::Decode)?;
    if u64::from(w) * u64::from(h) > MAX_DECODE_PIXELS {
        return Err(Skip::TooManyPixels);
    }
    if is_animated(format, bytes)? {
        return Err(Skip::Animated);
    }
    let decoded = decode(format, bytes)?;
    let orientation = match format {
        ImageFormat::Jpeg => crate::services::image_clean::jpeg_orientation(bytes)
            .and_then(|o| u8::try_from(o).ok())
            .and_then(Orientation::from_exif)
            .unwrap_or(Orientation::NoTransforms),
        _ => Orientation::NoTransforms,
    };
    let turned = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let (src_w, src_h) = (decoded.width(), decoded.height());
    // Width and height as shown.
    let (up_w, up_h) = if turned {
        (src_h, src_w)
    } else {
        (src_w, src_h)
    };
    if up_w <= VARIANT_WIDTHS[0] {
        return Err(Skip::Small);
    }

    let alpha = decoded.color().has_alpha();
    let (pixels, pixel_type) = if alpha {
        (decoded.into_rgba8().into_raw(), PixelType::U8x4)
    } else {
        (decoded.into_rgb8().into_raw(), PixelType::U8x3)
    };
    let mut source =
        Image::from_vec_u8(src_w, src_h, pixels, pixel_type).map_err(|_| Skip::Decode)?;
    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));

    let mut variants = Vec::new();
    for &vw in VARIANT_WIDTHS.iter().rev().filter(|&&vw| vw < up_w) {
        let vh = scaled(up_h, vw, up_w);
        let (dw, dh) = if turned { (vh, vw) } else { (vw, vh) };
        let mut resized = Image::new(dw, dh, pixel_type);
        resizer
            .resize(&source, &mut resized, &options)
            .map_err(|_| Skip::Decode)?;
        variants.push(Variant {
            w: vw,
            h: vh,
            bytes: encode(&resized, alpha, orientation)?,
        });
        // The next, smaller variant is made from this one.
        source = resized;
    }
    variants.reverse();
    Ok(variants)
}

/// `side × num / den`, rounded, at least 1.
fn scaled(side: u32, num: u32, den: u32) -> u32 {
    let v = (u64::from(side) * u64::from(num) * 2 + u64::from(den)) / (u64::from(den) * 2);
    u32::try_from(v).unwrap_or(u32::MAX).max(1)
}

/// Whether the file holds an animation: a GIF with more than one image,
/// a WebP whose VP8X header has the animation flag.
fn is_animated(format: ImageFormat, bytes: &[u8]) -> Result<bool, Skip> {
    match format {
        ImageFormat::Gif => Ok(gif_frames(bytes)? > 1),
        ImageFormat::Webp => {
            Ok(bytes.get(12..16) == Some(b"VP8X") && bytes.get(20).is_some_and(|f| f & 0x02 != 0))
        }
        _ => Ok(false),
    }
}

/// The number of image descriptors in a GIF, stopping at the second one;
/// the blocks are walked without decoding anything.
fn gif_frames(bytes: &[u8]) -> Result<usize, Skip> {
    use crate::services::image_clean::{gif_colour_table, gif_sub_blocks_end};
    let malformed = |_| Skip::Decode;
    let packed = *bytes.get(10).ok_or(Skip::Decode)?;
    let mut i = 13 + gif_colour_table(packed);
    let mut frames = 0;
    while let Some(&block) = bytes.get(i) {
        match block {
            0x21 => i = gif_sub_blocks_end(bytes, i + 2).map_err(malformed)?,
            0x2C => {
                frames += 1;
                if frames > 1 {
                    break;
                }
                let packed = *bytes.get(i + 9).ok_or(Skip::Decode)?;
                i = gif_sub_blocks_end(bytes, i + 10 + gif_colour_table(packed) + 1)
                    .map_err(malformed)?;
            }
            0x3B => break,
            _ => return Err(Skip::Decode),
        }
    }
    Ok(frames)
}

/// The picture decoded under the allocation limit (a JPEG as RGB8).
fn decode(format: ImageFormat, bytes: &[u8]) -> Result<DynamicImage, Skip> {
    let format = match format {
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Ico => return Err(Skip::Decode),
    };
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    reader.decode().map_err(|_| Skip::Decode)
}

/// `image` turned upright and encoded as lossy WebP.
fn encode(image: &Image<'_>, alpha: bool, orientation: Orientation) -> Result<Vec<u8>, Skip> {
    let (w, h) = (image.width(), image.height());
    let raw = image.buffer().to_vec();
    let mut upright = if alpha {
        DynamicImage::ImageRgba8(RgbaImage::from_raw(w, h, raw).ok_or(Skip::Decode)?)
    } else {
        DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, raw).ok_or(Skip::Decode)?)
    };
    upright.apply_orientation(orientation);
    let (w, h) = (upright.width(), upright.height());
    let encoder = if alpha {
        webp::Encoder::from_rgba(upright.as_bytes(), w, h)
    } else {
        webp::Encoder::from_rgb(upright.as_bytes(), w, h)
    };
    let memory = encoder
        .encode_simple(false, WEBP_QUALITY)
        .map_err(|_| Skip::Decode)?;
    Ok(memory.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::image_clean::orientation_segment;
    use crate::services::images::fixtures;
    use image::{ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = RgbImage::from_fn(w, h, |x, y| Rgb([(x % 256) as u8, (y % 256) as u8, 128]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
            .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    fn png_rgba(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_fn(w, h, |x, y| {
            Rgba([200, (y % 256) as u8, 50, (x * 255 / w) as u8])
        });
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    fn decode_webp(bytes: &[u8]) -> image::DynamicImage {
        assert!(bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP");
        image::load_from_memory_with_format(bytes, image::ImageFormat::WebP).unwrap()
    }

    #[test]
    fn skip_reasons_have_stable_names() {
        assert_eq!(Skip::Animated.as_str(), "animated");
        assert_eq!(Skip::TooManyPixels.as_str(), "too_many_pixels");
        assert_eq!(Skip::Decode.as_str(), "decode");
        assert_eq!(Skip::Small.as_str(), "small");
    }

    #[test]
    fn large_jpeg_gets_three_variants() {
        let variants = make(ImageFormat::Jpeg, &jpeg(3000, 2000)).unwrap();
        let sizes: Vec<_> = variants.iter().map(|v| (v.w, v.h)).collect();
        assert_eq!(sizes, [(640, 427), (1280, 853), (1920, 1280)]);
        for v in &variants {
            let img = decode_webp(&v.bytes);
            assert_eq!((img.width(), img.height()), (v.w, v.h));
        }
    }

    #[test]
    fn png_with_alpha_keeps_alpha() {
        let variants = make(ImageFormat::Png, &png_rgba(1000, 800)).unwrap();
        assert_eq!(variants.len(), 1);
        assert_eq!((variants[0].w, variants[0].h), (640, 512));
        let img = decode_webp(&variants[0].bytes);
        assert!(img.color().has_alpha());
        let rgba = img.to_rgba8();
        assert!(rgba.get_pixel(0, 0)[3] < 30, "left edge is transparent");
        assert!(rgba.get_pixel(639, 0)[3] > 220, "right edge is opaque");
    }

    #[test]
    fn narrow_picture_is_small() {
        assert_eq!(
            make(ImageFormat::Jpeg, &jpeg(600, 400)).unwrap_err(),
            Skip::Small
        );
        assert_eq!(
            make(ImageFormat::Jpeg, &jpeg(640, 400)).unwrap_err(),
            Skip::Small
        );
    }

    #[test]
    fn orientation_6_gives_portrait_variants() {
        // Stored landscape with a red top-left corner; orientation 6 turns
        // it a quarter clockwise, so the red corner shows top right.
        let img = RgbImage::from_fn(2000, 1500, |x, y| {
            if x < 300 && y < 300 {
                Rgb([255, 0, 0])
            } else {
                Rgb([128, 128, 128])
            }
        });
        let mut plain = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut plain, 85)
            .write_image(img.as_raw(), 2000, 1500, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut rotated = plain[..2].to_vec();
        rotated.extend(orientation_segment(6));
        rotated.extend_from_slice(&plain[2..]);
        let variants = make(ImageFormat::Jpeg, &rotated).unwrap();
        let sizes: Vec<_> = variants.iter().map(|v| (v.w, v.h)).collect();
        assert_eq!(sizes, [(640, 853), (1280, 1707)]);
        for v in &variants {
            assert!(v.h > v.w);
            let img = decode_webp(&v.bytes).to_rgb8();
            assert_eq!((img.width(), img.height()), (v.w, v.h));
            let red = |p: &Rgb<u8>| p[0] > 200 && p[1] < 60;
            assert!(red(img.get_pixel(v.w - 5, 5)), "top right is red");
            assert!(!red(img.get_pixel(5, 5)), "top left is not");
            assert!(!red(img.get_pixel(v.w - 5, v.h - 5)), "bottom right is not");
        }
    }

    #[test]
    fn animated_gif_is_skipped() {
        let frame = || image::Frame::new(RgbaImage::from_pixel(800, 10, Rgba([255, 0, 0, 255])));
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            enc.encode_frames([frame(), frame()]).unwrap();
        }
        assert_eq!(make(ImageFormat::Gif, &out).unwrap_err(), Skip::Animated);
    }

    #[test]
    fn still_gif_gets_variants() {
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            enc.encode_frame(image::Frame::new(RgbaImage::from_pixel(
                800,
                10,
                Rgba([0, 0, 255, 255]),
            )))
            .unwrap();
        }
        let variants = make(ImageFormat::Gif, &out).unwrap();
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0].w, 640);
    }

    #[test]
    fn animated_webp_is_skipped() {
        let mut b = fixtures::webp(2000, 1000);
        b[20] |= 0x02;
        assert_eq!(make(ImageFormat::Webp, &b).unwrap_err(), Skip::Animated);
    }

    #[test]
    fn too_many_pixels_is_refused_before_decoding() {
        // Header only: a decode would fail with `Decode`.
        let b = fixtures::jpeg(8000, 6000);
        assert_eq!(
            make(ImageFormat::Jpeg, &b).unwrap_err(),
            Skip::TooManyPixels
        );
    }

    #[test]
    fn garbage_after_header_is_decode() {
        let mut png = fixtures::png(1000, 800);
        png.extend(std::iter::repeat_n(0xA5, 4096));
        assert_eq!(make(ImageFormat::Png, &png).unwrap_err(), Skip::Decode);
        let mut jpeg = fixtures::jpeg(1000, 800);
        jpeg.truncate(jpeg.len() - 2);
        jpeg.extend(std::iter::repeat_n(0xA5, 4096));
        assert_eq!(make(ImageFormat::Jpeg, &jpeg).unwrap_err(), Skip::Decode);
        assert_eq!(
            make(ImageFormat::Jpeg, b"nothing").unwrap_err(),
            Skip::Decode
        );
    }
}
