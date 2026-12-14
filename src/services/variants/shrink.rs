//! Recompressing an original in its own format, at most a given width
//! (Storage › Recompress large originals).

use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, MulDiv, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::{DynamicImage, ImageDecoder};

use super::decode::{
    decode, decoder, is_animated, orientation_of, quarter_turn, scaled, upright, work_peak,
};
use super::{DecodeBudget, MAX_DECODE_PIXELS, Skip};
use crate::services::images::{self, ImageFormat};

/// JPEG quality, and WebP lossy quality, of a recompressed original.
pub(crate) const RECOMPRESS_QUALITY: u8 = 85;

/// What recompressing an original makes of it: its size as shown, and
/// the size it gets (at most the given width; the same when narrower).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shrink {
    pub w: u32,
    pub h: u32,
    pub to_w: u32,
    pub to_h: u32,
}

impl Shrink {
    /// It gets narrower (else it is only encoded again).
    pub(crate) fn resized(&self) -> bool {
        self.to_w != self.w
    }
}

/// Whether a `format` file can be recompressed to at most `max_w` px wide
/// (as shown) under `budget`, from its header alone: nothing is decoded.
///
/// - `Animated`: an animated WebP (or GIF).
/// - `TooManyPixels`: more than [`MAX_DECODE_PIXELS`], or the work
///   ([`work_peak`]: the decoded picture, its 8-bit copy, the resizer's
///   intermediate and the result; three times the 8-bit picture when it
///   keeps its size, which also covers turning it upright and the
///   encoder) is over the budget.
/// - `Decode`: the header cannot be read.
/// - `ColourProfile`: a WebP with an ICC profile, which a WebP encoded
///   again would lose.
///
/// A leading part of the file is enough when it holds the whole header.
pub(crate) fn decodable(
    format: ImageFormat,
    bytes: &[u8],
    budget: DecodeBudget,
    max_w: u32,
) -> Result<Shrink, Skip> {
    let (w, h) = images::dimensions(bytes).ok_or(Skip::Decode)?;
    if u64::from(w) * u64::from(h) > MAX_DECODE_PIXELS {
        return Err(Skip::TooManyPixels);
    }
    if is_animated(format, bytes)? {
        return Err(Skip::Animated);
    }
    let turned = quarter_turn(orientation_of(format, bytes));
    let (up_w, up_h) = if turned { (h, w) } else { (w, h) };
    let (to_w, to_h) = if up_w > max_w {
        (max_w, scaled(up_h, max_w, up_w))
    } else {
        (up_w, up_h)
    };
    let stored = if turned { (to_h, to_w) } else { (to_w, to_h) };
    let mut decoder = decoder(format, bytes, budget)?;
    let (dw, dh) = decoder.dimensions();
    if work_peak(dw, dh, decoder.color_type(), stored) > budget.work_bytes {
        return Err(Skip::TooManyPixels);
    }
    if format == ImageFormat::Webp && has_profile(decoder.icc_profile()) {
        return Err(Skip::ColourProfile);
    }
    Ok(Shrink {
        w: up_w,
        h: up_h,
        to_w,
        to_h,
    })
}

/// Whether a decoder's answer holds an ICC profile.
fn has_profile(icc: image::ImageResult<Option<Vec<u8>>>) -> bool {
    icc.ok().flatten().is_some_and(|icc| !icc.is_empty())
}

/// The ICC colour profile `bytes` (a `format` file) carries, if any.
fn icc_profile(format: ImageFormat, bytes: &[u8], budget: DecodeBudget) -> Option<Vec<u8>> {
    let mut decoder = decoder(format, bytes, budget).ok()?;
    decoder
        .icc_profile()
        .ok()
        .flatten()
        .filter(|icc| !icc.is_empty())
}

/// `bytes` (a JPEG, PNG or WebP file) recompressed in its own format:
/// decoded under `budget` ([`decodable`] first), turned upright (Exif),
/// resized to at most `max_w` px wide (Lanczos3) and encoded again: JPEG
/// at quality [`RECOMPRESS_QUALITY`] with no metadata but its ICC colour
/// profile, PNG at the best compression with its ICC profile, WebP lossy
/// at quality [`RECOMPRESS_QUALITY`] (a WebP with a profile is refused by
/// [`decodable`]). A picture
/// of more than 8 bits per channel comes out as 8 bits. Pure and
/// blocking.
pub(crate) fn shrink(
    format: ImageFormat,
    bytes: &[u8],
    budget: DecodeBudget,
    max_w: u32,
) -> Result<(Shrink, Vec<u8>), Skip> {
    let plan = decodable(format, bytes, budget, max_w)?;
    let icc = icc_profile(format, bytes, budget);
    let orientation = orientation_of(format, bytes);
    let turned = quarter_turn(orientation);
    let stored = if turned {
        (plan.to_h, plan.to_w)
    } else {
        (plan.to_w, plan.to_h)
    };
    let decoded = decode(format, bytes, stored, budget)?;
    let alpha = decoded.color().has_alpha();
    let picture = if plan.resized() {
        let (src_w, src_h) = (decoded.width(), decoded.height());
        let (pixels, pixel_type) = if alpha {
            (decoded.into_rgba8().into_raw(), PixelType::U8x4)
        } else {
            (decoded.into_rgb8().into_raw(), PixelType::U8x3)
        };
        let mut source = Image::from_vec_u8(src_w, src_h, pixels, pixel_type).map_err(|e| {
            tracing::warn!(error = %e, "recompress: pixel buffer refused");
            Skip::Decode
        })?;
        if alpha {
            MulDiv::default()
                .multiply_alpha_inplace(&mut source)
                .map_err(|e| {
                    tracing::warn!(error = %e, "recompress: alpha refused");
                    Skip::Decode
                })?;
        }
        let mut resized = Image::new(stored.0, stored.1, pixel_type);
        let options = ResizeOptions::new()
            .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
            .use_alpha(false);
        Resizer::new()
            .resize(&source, &mut resized, &options)
            .map_err(|e| {
                tracing::warn!(error = %e, "recompress: resize failed");
                Skip::Decode
            })?;
        drop(source);
        upright(&resized, alpha, orientation)?
    } else {
        let mut picture = if alpha {
            DynamicImage::ImageRgba8(decoded.into_rgba8())
        } else {
            DynamicImage::ImageRgb8(decoded.into_rgb8())
        };
        picture.apply_orientation(orientation);
        picture
    };
    let (to_w, to_h) = (picture.width(), picture.height());
    let out = encode_as(format, &picture, icc)?;
    Ok((Shrink { to_w, to_h, ..plan }, out))
}

/// `picture` (RGB8 or RGBA8) encoded as a `format` file, with the ICC
/// colour profile `icc` (JPEG and PNG; a WebP gets none).
fn encode_as(
    format: ImageFormat,
    picture: &DynamicImage,
    icc: Option<Vec<u8>>,
) -> Result<Vec<u8>, Skip> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
    let (w, h) = (picture.width(), picture.height());
    let alpha = picture.color().has_alpha();
    let failed = |e: &dyn std::fmt::Debug| {
        tracing::warn!(error = ?e, width = w, "recompress: encoding failed");
        Skip::Decode
    };
    let mut out = Vec::new();
    match format {
        ImageFormat::Jpeg => {
            // A JPEG has no alpha; the encoder writes no metadata but the
            // colour profile.
            let rgb;
            let pixels = if alpha {
                rgb = picture.to_rgb8();
                rgb.as_raw().as_slice()
            } else {
                picture.as_bytes()
            };
            let mut encoder =
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, RECOMPRESS_QUALITY);
            if let Some(icc) = icc {
                encoder.set_icc_profile(icc).map_err(|e| failed(&e))?;
            }
            encoder
                .write_image(pixels, w, h, image::ExtendedColorType::Rgb8)
                .map_err(|e| failed(&e))?;
        }
        ImageFormat::Png => {
            let color = if alpha {
                image::ExtendedColorType::Rgba8
            } else {
                image::ExtendedColorType::Rgb8
            };
            let mut encoder =
                PngEncoder::new_with_quality(&mut out, CompressionType::Best, PngFilter::Adaptive);
            if let Some(icc) = icc {
                encoder.set_icc_profile(icc).map_err(|e| failed(&e))?;
            }
            encoder
                .write_image(picture.as_bytes(), w, h, color)
                .map_err(|e| failed(&e))?;
        }
        ImageFormat::Webp => {
            let encoder = if alpha {
                webp::Encoder::from_rgba(picture.as_bytes(), w, h)
            } else {
                webp::Encoder::from_rgb(picture.as_bytes(), w, h)
            };
            let memory = encoder
                .encode_simple(false, f32::from(RECOMPRESS_QUALITY))
                .map_err(|e| failed(&e))?;
            out = memory.to_vec();
        }
        ImageFormat::Gif | ImageFormat::Ico => return Err(Skip::Decode),
    }
    Ok(out)
}
