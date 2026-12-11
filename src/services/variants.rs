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
use fast_image_resize::{FilterType, MulDiv, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::metadata::Orientation;
use image::{ColorType, DynamicImage, ImageDecoder, ImageReader, Limits, RgbImage, RgbaImage};

use crate::services::images::{self, ImageFormat};

/// The widths of the variants, smallest first; only those below the
/// picture's (upright) width are made.
pub(crate) const VARIANT_WIDTHS: [u32; 3] = crate::render::media_url::VARIANT_WIDTHS;

/// The most pixels (width × height from the header) that are decoded.
pub(crate) const MAX_DECODE_PIXELS: u64 = 40_000_000;

/// How much memory the pixels of one image may take while its variants
/// are made (`MEDIA_DECODE_BUDGET_MIB`, [`work_peak`]): the decoded
/// picture, its 8-bit copy, the resizer's intermediate and the largest
/// variant. At the default 180 MiB a 40 MP RGB picture fits in every usual
/// shape: about 150 MiB in landscape, 173 MiB at 2:3 and 179.5 MiB at 9:16
/// in portrait (stored so, or turned by Exif: its 1920 px wide variant is
/// taller); a taller one such as 1:2 (185 MiB) and a 40 MP RGBA one (about
/// 200 MiB) are refused. Measured with the rest of the app, the peak stays
/// under a 256 MiB container (docs/benchmarks.md §4.1). The 40 MP cap
/// ([`MAX_DECODE_PIXELS`]) does not move with the budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeBudget {
    work_bytes: u64,
}

impl DecodeBudget {
    /// The decoder's own buffers (a JPEG's component planes, a PNG's rows)
    /// on top of the decoded picture.
    const DECODER_HEADROOM: u64 = 16 * 1024 * 1024;

    /// A budget of `mib` MiB (the configuration checks the range).
    pub fn from_mib(mib: u32) -> Self {
        Self {
            work_bytes: u64::from(mib) * 1024 * 1024,
        }
    }

    /// The `image::Limits` allocation cap of one decode: the budget plus
    /// 16 MiB. The budget is checked before decoding and already bounds the
    /// decoded picture, so the cap only adds room for the decoder's own
    /// buffers; it follows the budget so a larger one admits larger
    /// pictures (196 MiB at the default, above the 192 MiB the fixed
    /// 176 MiB budget used).
    fn max_alloc(self) -> u64 {
        self.work_bytes + Self::DECODER_HEADROOM
    }
}

impl Default for DecodeBudget {
    fn default() -> Self {
        Self::from_mib(crate::config::DEFAULT_MEDIA_DECODE_BUDGET_MIB)
    }
}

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
    /// A WebP that carries an ICC colour profile: the WebP encoder cannot
    /// write one back, so it is not recompressed (Recompress large
    /// originals only; the variant job never returns it).
    ColourProfile,
}

impl Skip {
    /// The reason as stored in `media.variant_error`.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Animated => "animated",
            Self::TooManyPixels => "too_many_pixels",
            Self::Decode => "decode",
            Self::Small => "small",
            Self::ColourProfile => "colour_profile",
        }
    }
}

/// The WebP variants of `bytes` (a `format` file), ascending by width.
///
/// The resizing runs on the picture as stored and each variant is turned
/// upright afterwards, so a rotated copy of the full picture is never held
/// in memory (the result matches turning first, up to rounding).
pub(crate) fn make(
    format: ImageFormat,
    bytes: &[u8],
    budget: DecodeBudget,
) -> Result<Vec<Variant>, Skip> {
    let (w, h) = images::dimensions(bytes).ok_or(Skip::Decode)?;
    if u64::from(w) * u64::from(h) > MAX_DECODE_PIXELS {
        return Err(Skip::TooManyPixels);
    }
    if is_animated(format, bytes)? {
        return Err(Skip::Animated);
    }
    let orientation = orientation_of(format, bytes);
    let turned = quarter_turn(orientation);
    // Width as shown, from the header: a small picture is not decoded.
    let (head_w, head_h) = if turned { (h, w) } else { (w, h) };
    if head_w <= VARIANT_WIDTHS[0] {
        return Err(Skip::Small);
    }
    // The largest variant, as stored (before turning upright).
    let largest = VARIANT_WIDTHS
        .iter()
        .rev()
        .copied()
        .find(|&vw| vw < head_w)
        .unwrap_or(VARIANT_WIDTHS[0]);
    let largest_h = scaled(head_h, largest, head_w);
    let resized = if turned {
        (largest_h, largest)
    } else {
        (largest, largest_h)
    };
    let decoded = decode(format, bytes, resized, budget)?;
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
    let mut source = Image::from_vec_u8(src_w, src_h, pixels, pixel_type).map_err(|e| {
        tracing::warn!(error = %e, "image variant: pixel buffer refused");
        Skip::Decode
    })?;
    // Colours are resized multiplied by alpha. The resizer would make a
    // premultiplied copy of the whole picture; it is done in place instead,
    // and each variant is divided back when it is encoded.
    if alpha {
        MulDiv::default()
            .multiply_alpha_inplace(&mut source)
            .map_err(|e| {
                tracing::warn!(error = %e, "image variant: alpha refused");
                Skip::Decode
            })?;
    }
    let mut resizer = Resizer::new();
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(false);

    // Every size is resized first, each from the next larger one, and the
    // full picture and the resizer's buffers are let go before anything is
    // encoded: the WebP encoder (its alpha plane above all) needs tens of
    // MiB of its own.
    let mut resized_all: Vec<(u32, u32, Image<'static>)> = Vec::new();
    for &vw in VARIANT_WIDTHS.iter().rev().filter(|&&vw| vw < up_w) {
        let vh = scaled(up_h, vw, up_w);
        let (dw, dh) = if turned { (vh, vw) } else { (vw, vh) };
        let mut resized = Image::new(dw, dh, pixel_type);
        let from = resized_all.last().map_or(&source, |(_, _, img)| img);
        resizer.resize(from, &mut resized, &options).map_err(|e| {
            tracing::warn!(error = %e, width = vw, "image variant: resize failed");
            Skip::Decode
        })?;
        if resized_all.is_empty() {
            // The largest is made: the picture and the big buffers go.
            source = Image::new(1, 1, pixel_type);
            resizer.reset_internal_buffers();
        }
        resized_all.push((vw, vh, resized));
    }
    drop(source);
    drop(resizer);
    let mut variants = Vec::with_capacity(resized_all.len());
    while let Some((w, h, image)) = resized_all.pop() {
        variants.push(Variant {
            w,
            h,
            bytes: encode(&image, alpha, orientation)?,
        });
    }
    Ok(variants)
}

/// `side × num / den`, rounded, at least 1.
fn scaled(side: u32, num: u32, den: u32) -> u32 {
    let v = (u64::from(side) * u64::from(num) * 2 + u64::from(den)) / (u64::from(den) * 2);
    u32::try_from(v).unwrap_or(u32::MAX).max(1)
}

/// The Exif orientation of a JPEG (none for the other formats).
fn orientation_of(format: ImageFormat, bytes: &[u8]) -> Orientation {
    match format {
        ImageFormat::Jpeg => crate::services::image_clean::jpeg_orientation(bytes)
            .and_then(|o| u8::try_from(o).ok())
            .and_then(Orientation::from_exif)
            .unwrap_or(Orientation::NoTransforms),
        _ => Orientation::NoTransforms,
    }
}

/// Whether `orientation` turns the picture a quarter (width and height
/// swap when it is shown).
fn quarter_turn(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Whether the file holds an animation: a GIF with more than one image,
/// a WebP whose VP8X header has the animation flag. Header only.
pub(crate) fn is_animated(format: ImageFormat, bytes: &[u8]) -> Result<bool, Skip> {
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
/// The decoder's colour type is read first: when making the variants
/// (the largest `resized` as stored) would take more than `budget`
/// ([`work_peak`]), nothing is decoded.
fn decode(
    format: ImageFormat,
    bytes: &[u8],
    resized: (u32, u32),
    budget: DecodeBudget,
) -> Result<DynamicImage, Skip> {
    let decoder = decoder(format, bytes, budget)?;
    let (w, h) = decoder.dimensions();
    if work_peak(w, h, decoder.color_type(), resized) > budget.work_bytes {
        return Err(Skip::TooManyPixels);
    }
    DynamicImage::from_decoder(decoder).map_err(|e| {
        tracing::warn!(error = %e, "image variant: cannot decode");
        Skip::Decode
    })
}

/// The decoder of `bytes` under the allocation limit of `budget`, with
/// its header read (nothing decoded yet).
fn decoder(
    format: ImageFormat,
    bytes: &[u8],
    budget: DecodeBudget,
) -> Result<impl ImageDecoder + '_, Skip> {
    let format = match format {
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Ico => return Err(Skip::Decode),
    };
    let mut limits = Limits::default();
    limits.max_alloc = Some(budget.max_alloc());
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    reader.into_decoder().map_err(|e| {
        tracing::debug!(error = %e, "image: cannot read the header");
        Skip::Decode
    })
}

/// Bytes of pixels held at once to make the variants of a `w`×`h`
/// picture of `color` whose largest variant is `dw`×`dh` (as stored): the
/// decoded buffer plus its RGB8 or RGBA8 copy unless it already is one,
/// then that 8-bit picture with the resizer's intermediate (the source
/// width at the variant's height, or the variant's width at the source
/// height) and the variant. Both resize orders need about the same
/// intermediate (the picture scaled one way only), so a portrait picture,
/// whose variant is taller, needs more than a landscape one.
fn work_peak(w: u32, h: u32, color: ColorType, (dw, dh): (u32, u32)) -> u64 {
    let pixels = u64::from(w) * u64::from(h);
    let decoded = pixels * u64::from(color.bytes_per_pixel());
    let bpp = if color.has_alpha() { 4 } else { 3 };
    let eight_bit = pixels * bpp;
    let copy = match color {
        ColorType::Rgb8 | ColorType::Rgba8 => 0,
        _ => eight_bit,
    };
    let (w, h, dw, dh) = (u64::from(w), u64::from(h), u64::from(dw), u64::from(dh));
    let intermediate = (w * dh).max(dw * h) * bpp;
    let variant = dw * dh * bpp;
    (decoded + copy).max(eight_bit + intermediate + variant)
}

/// `image` turned upright and encoded as lossy WebP.
fn encode(image: &Image<'_>, alpha: bool, orientation: Orientation) -> Result<Vec<u8>, Skip> {
    let upright = upright(image, alpha, orientation)?;
    let (w, h) = (upright.width(), upright.height());
    let encoder = if alpha {
        webp::Encoder::from_rgba(upright.as_bytes(), w, h)
    } else {
        webp::Encoder::from_rgb(upright.as_bytes(), w, h)
    };
    let memory = encoder.encode_simple(false, WEBP_QUALITY).map_err(|e| {
        tracing::warn!(error = ?e, width = w, "image variant: WebP encoding failed");
        Skip::Decode
    })?;
    Ok(memory.to_vec())
}

/// A resized `image` (premultiplied when `alpha`, see [`make`]) back to
/// plain alpha and turned upright.
fn upright(image: &Image<'_>, alpha: bool, orientation: Orientation) -> Result<DynamicImage, Skip> {
    let (w, h) = (image.width(), image.height());
    let mut raw = image.buffer().to_vec();
    if alpha {
        // Resized premultiplied (see `make`): back to plain alpha.
        let mut plain = Image::from_slice_u8(w, h, &mut raw, PixelType::U8x4).map_err(|e| {
            tracing::warn!(error = %e, "image variant: pixel buffer refused");
            Skip::Decode
        })?;
        MulDiv::default()
            .divide_alpha_inplace(&mut plain)
            .map_err(|e| {
                tracing::warn!(error = %e, "image variant: alpha refused");
                Skip::Decode
            })?;
    }
    let mut upright = if alpha {
        DynamicImage::ImageRgba8(RgbaImage::from_raw(w, h, raw).ok_or(Skip::Decode)?)
    } else {
        DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, raw).ok_or(Skip::Decode)?)
    };
    upright.apply_orientation(orientation);
    Ok(upright)
}

/// Return the allocator's free memory to the system (glibc keeps it per
/// arena otherwise, which adds to the next decode's peak). No-op elsewhere.
pub(crate) fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` only releases free heap pages; it takes no
    // pointers and is safe to call from any thread.
    unsafe {
        libc::malloc_trim(0);
    }
}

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
    fn shrink_scales_a_wide_jpeg_upright_to_the_width() {
        // Stored 2000×1500 with orientation 6: shown 1500×2000.
        let (plan, out) = shrink(
            ImageFormat::Jpeg,
            &red_corner_jpeg(6),
            DecodeBudget::default(),
            1000,
        )
        .unwrap();
        assert_eq!(
            (plan.w, plan.h, plan.to_w, plan.to_h),
            (1500, 2000, 1000, 1333)
        );
        assert!(crate::services::image_clean::jpeg_orientation(&out).is_none());
        let img = image::load_from_memory_with_format(&out, image::ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8();
        assert_eq!((img.width(), img.height()), (1000, 1333));
        // The red corner shows top right, as on the turned original.
        let red = |p: &Rgb<u8>| p[0] > 200 && p[1] < 60;
        assert!(red(img.get_pixel(995, 5)));
        assert!(!red(img.get_pixel(5, 5)));
    }

    #[test]
    fn shrink_keeps_a_narrow_png_and_its_alpha() {
        let (plan, out) = shrink(
            ImageFormat::Png,
            &png_rgba(1000, 800),
            DecodeBudget::default(),
            2560,
        )
        .unwrap();
        assert!(!plan.resized());
        let img = image::load_from_memory_with_format(&out, image::ImageFormat::Png).unwrap();
        assert_eq!((img.width(), img.height()), (1000, 800));
        assert!(img.color().has_alpha());
    }

    #[test]
    fn decodable_reads_the_header_only() {
        // Header only: nothing could be decoded.
        assert_eq!(
            decodable(
                ImageFormat::Jpeg,
                &fixtures::jpeg(8000, 6000),
                DecodeBudget::default(),
                2560
            )
            .unwrap_err(),
            Skip::TooManyPixels
        );
        let mut animated = fixtures::webp(3000, 2000);
        animated[20] |= 0x02;
        assert_eq!(
            decodable(ImageFormat::Webp, &animated, DecodeBudget::default(), 2560).unwrap_err(),
            Skip::Animated
        );
        // The first part of a real file is enough.
        let full = jpeg(3000, 2000);
        let plan = decodable(
            ImageFormat::Jpeg,
            &full[..full.len() / 2],
            DecodeBudget::default(),
            2560,
        )
        .unwrap();
        assert_eq!((plan.w, plan.to_w, plan.to_h), (3000, 2560, 1707));
        // 3000×2000 RGB needs about 37 MB: over a 32 MiB budget.
        assert_eq!(
            decodable(ImageFormat::Jpeg, &full, DecodeBudget::from_mib(32), 2560).unwrap_err(),
            Skip::TooManyPixels
        );
    }

    #[test]
    fn skip_reasons_have_stable_names() {
        assert_eq!(Skip::Animated.as_str(), "animated");
        assert_eq!(Skip::TooManyPixels.as_str(), "too_many_pixels");
        assert_eq!(Skip::Decode.as_str(), "decode");
        assert_eq!(Skip::Small.as_str(), "small");
        assert_eq!(Skip::ColourProfile.as_str(), "colour_profile");
    }

    #[test]
    fn large_jpeg_gets_three_variants() {
        let variants = make(
            ImageFormat::Jpeg,
            &jpeg(3000, 2000),
            DecodeBudget::default(),
        )
        .unwrap();
        let sizes: Vec<_> = variants.iter().map(|v| (v.w, v.h)).collect();
        assert_eq!(sizes, [(640, 427), (1280, 853), (1920, 1280)]);
        for v in &variants {
            let img = decode_webp(&v.bytes);
            assert_eq!((img.width(), img.height()), (v.w, v.h));
        }
    }

    #[test]
    fn png_with_alpha_keeps_alpha() {
        let variants = make(
            ImageFormat::Png,
            &png_rgba(1000, 800),
            DecodeBudget::default(),
        )
        .unwrap();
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
            make(ImageFormat::Jpeg, &jpeg(600, 400), DecodeBudget::default()).unwrap_err(),
            Skip::Small
        );
        assert_eq!(
            make(ImageFormat::Jpeg, &jpeg(640, 400), DecodeBudget::default()).unwrap_err(),
            Skip::Small
        );
    }

    /// A 2000×1500 JPEG with a red top-left square and Exif `orientation`.
    fn red_corner_jpeg(orientation: u16) -> Vec<u8> {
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
        let mut out = plain[..2].to_vec();
        out.extend(orientation_segment(orientation));
        out.extend_from_slice(&plain[2..]);
        out
    }

    /// Which corner of each variant is red: `(right, bottom)`.
    fn assert_red_corner(variants: &[Variant], right: bool, bottom: bool) {
        let red = |p: &Rgb<u8>| p[0] > 200 && p[1] < 60;
        for v in variants {
            let img = decode_webp(&v.bytes).to_rgb8();
            assert_eq!((img.width(), img.height()), (v.w, v.h));
            for (r, b) in [(false, false), (true, false), (false, true), (true, true)] {
                let x = if r { v.w - 5 } else { 5 };
                let y = if b { v.h - 5 } else { 5 };
                assert_eq!(
                    red(img.get_pixel(x, y)),
                    (r, b) == (right, bottom),
                    "{}px variant, corner right={r} bottom={b}",
                    v.w
                );
            }
        }
    }

    #[test]
    fn orientation_6_gives_portrait_variants() {
        // Orientation 6 turns the stored picture a quarter clockwise: the
        // red corner shows top right.
        let variants = make(
            ImageFormat::Jpeg,
            &red_corner_jpeg(6),
            DecodeBudget::default(),
        )
        .unwrap();
        let sizes: Vec<_> = variants.iter().map(|v| (v.w, v.h)).collect();
        assert_eq!(sizes, [(640, 853), (1280, 1707)]);
        assert!(variants.iter().all(|v| v.h > v.w));
        assert_red_corner(&variants, true, false);
    }

    #[test]
    fn orientation_3_turns_half_way() {
        let variants = make(
            ImageFormat::Jpeg,
            &red_corner_jpeg(3),
            DecodeBudget::default(),
        )
        .unwrap();
        let sizes: Vec<_> = variants.iter().map(|v| (v.w, v.h)).collect();
        assert_eq!(sizes, [(640, 480), (1280, 960), (1920, 1440)]);
        assert_red_corner(&variants, true, true);
    }

    #[test]
    fn orientation_8_turns_anticlockwise() {
        let variants = make(
            ImageFormat::Jpeg,
            &red_corner_jpeg(8),
            DecodeBudget::default(),
        )
        .unwrap();
        let sizes: Vec<_> = variants.iter().map(|v| (v.w, v.h)).collect();
        assert_eq!(sizes, [(640, 853), (1280, 1707)]);
        assert_red_corner(&variants, false, true);
    }

    #[test]
    fn portrait_jpeg_narrow_when_upright_is_small() {
        // Stored 1000×600, shown 600×1000: small, decided from the header.
        let plain = jpeg(1000, 600);
        let mut b = plain[..2].to_vec();
        b.extend(orientation_segment(6));
        b.extend_from_slice(&plain[2..]);
        assert_eq!(
            make(ImageFormat::Jpeg, &b, DecodeBudget::default()).unwrap_err(),
            Skip::Small
        );
        // A header-only file (nothing to decode) is still small.
        assert_eq!(
            make(
                ImageFormat::Jpeg,
                &fixtures::jpeg(600, 400),
                DecodeBudget::default()
            )
            .unwrap_err(),
            Skip::Small
        );
    }

    #[test]
    fn work_peak_counts_the_copy_the_intermediate_and_the_variant() {
        use image::ColorType;
        // 10 x 10 to 5 x 4: intermediate max(10 x 4, 5 x 10) = 50 pixels,
        // variant 20 pixels.
        let small = (5, 4);
        assert_eq!(work_peak(10, 10, ColorType::Rgb8, small), 300 + 150 + 60);
        assert_eq!(work_peak(10, 10, ColorType::Rgba8, small), 400 + 200 + 80);
        assert_eq!(work_peak(10, 10, ColorType::L8, small), 300 + 150 + 60);
        // Decoding a 16-bit picture and its 8-bit copy is the peak here.
        assert_eq!(work_peak(10, 10, ColorType::Rgba16, small), 800 + 400);
        assert_eq!(work_peak(10, 10, ColorType::Rgb16, small), 600 + 300);
    }

    /// The work of a `w`×`h` picture of `color`, shown as stored (or turned
    /// by Exif when `turned`), with its largest variant (1920 px wide).
    fn peak_of(w: u32, h: u32, color: ColorType, turned: bool) -> u64 {
        let (up_w, up_h) = if turned { (h, w) } else { (w, h) };
        let tall = scaled(up_h, 1920, up_w);
        let resized = if turned { (tall, 1920) } else { (1920, tall) };
        work_peak(w, h, color, resized)
    }

    #[test]
    fn default_budget_is_180_mib_and_its_decode_cap_follows() {
        let budget = DecodeBudget::default();
        assert_eq!(budget, DecodeBudget::from_mib(180));
        assert_eq!(budget.work_bytes, 180 * 1024 * 1024);
        assert_eq!(budget.max_alloc(), 196 * 1024 * 1024);
        assert_eq!(DecodeBudget::from_mib(300).max_alloc(), 316 * 1024 * 1024);
    }

    #[test]
    fn a_40_mp_rgb_photo_up_to_9_16_fits_the_default_budget() {
        let budget = DecodeBudget::default().work_bytes;
        let fits = |w, h, color, turned| peak_of(w, h, color, turned) <= budget;
        // Landscape 3:2.
        assert!(fits(7744, 5164, ColorType::Rgb8, false));
        // Portrait 2:3, stored so; its 1920 px wide variant is 2879 px high.
        assert!(fits(5164, 7744, ColorType::Rgb8, false));
        // Landscape turned by Exif 6 or 8: the variant as stored.
        assert!(fits(7744, 5164, ColorType::Rgb8, true));
        // 9:16 portrait (about 179.5 MiB).
        assert!(fits(4743, 8433, ColorType::Rgb8, false));
        assert!(fits(8433, 4743, ColorType::Rgb8, true));
        // A tall narrow picture of 20 MP.
        assert!(fits(2000, 10000, ColorType::Rgb8, false));
    }

    #[test]
    fn the_default_budget_refuses_1_2_and_40_mp_rgba() {
        let budget = DecodeBudget::default().work_bytes;
        let over = |w, h, color| peak_of(w, h, color, false) > budget;
        // 1:2 portrait, 40 MP (about 185 MiB).
        assert!(over(4472, 8944, ColorType::Rgb8));
        assert!(over(7744, 5164, ColorType::Rgba8));
        assert!(over(7744, 5164, ColorType::Rgb16));
        // 24 MP of 16-bit RGBA: 192 MB decoded plus 96 MB converted.
        assert!(work_peak(6000, 4000, ColorType::Rgba16, (1920, 1280)) > budget);
    }

    #[test]
    fn a_larger_budget_admits_1_2_and_40_mp_rgba() {
        let budget = DecodeBudget::from_mib(256).work_bytes;
        assert!(peak_of(4472, 8944, ColorType::Rgb8, false) <= budget);
        assert!(peak_of(7744, 5164, ColorType::Rgba8, false) <= budget);
        assert!(peak_of(5164, 7744, ColorType::Rgba8, false) <= budget);
    }

    #[test]
    fn rgba_over_the_budget_gets_no_variants() {
        // 40 MP of RGBA is refused before it is decoded.
        let (w, h) = (7744, 5164);
        let img = RgbaImage::from_pixel(w, h, Rgba([10, 20, 30, 128]));
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new_with_quality(
            &mut out,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::NoFilter,
        )
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)
        .unwrap();
        drop(img);
        assert_eq!(
            make(ImageFormat::Png, &out, DecodeBudget::default()).unwrap_err(),
            Skip::TooManyPixels
        );
    }

    /// CRC-32 (PNG chunks).
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(kind);
        c.extend_from_slice(data);
        let mut crc_input = kind.to_vec();
        crc_input.extend_from_slice(data);
        c.extend_from_slice(&crc32(&crc_input).to_be_bytes());
        c
    }

    #[test]
    fn large_16_bit_png_is_refused_before_decoding() {
        // 4200×4200 = 17.6 MP, under the pixel budget, but 16-bit RGBA
        // needs 141 MB decoded plus 71 MB for the 8-bit copy. The file
        // has no image data: a decode would fail with `Decode`.
        let mut ihdr = 4200u32.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&4200u32.to_be_bytes());
        ihdr.extend_from_slice(&[16, 6, 0, 0, 0]);
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        b.extend(png_chunk(b"IHDR", &ihdr));
        b.extend(png_chunk(b"IDAT", &[]));
        b.extend(png_chunk(b"IEND", &[]));
        assert_eq!(
            make(ImageFormat::Png, &b, DecodeBudget::default()).unwrap_err(),
            Skip::TooManyPixels
        );
    }

    #[test]
    fn small_16_bit_png_gets_variants() {
        let img = image::ImageBuffer::<Rgba<u16>, _>::from_fn(800, 100, |x, _| {
            Rgba([60_000, 1_000, 30_000, (x * 80) as u16])
        });
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(
                &img.as_raw()
                    .iter()
                    .flat_map(|v| v.to_ne_bytes())
                    .collect::<Vec<_>>(),
                800,
                100,
                image::ExtendedColorType::Rgba16,
            )
            .unwrap();
        let variants = make(ImageFormat::Png, &out, DecodeBudget::default()).unwrap();
        assert_eq!(variants.len(), 1);
        assert_eq!((variants[0].w, variants[0].h), (640, 80));
        assert!(decode_webp(&variants[0].bytes).color().has_alpha());
    }

    #[test]
    fn broken_gif_blocks_are_decode() {
        let still = |tail: &[u8]| {
            let mut b = fixtures::gif(800, 10);
            b.truncate(13);
            b.extend_from_slice(tail);
            b
        };
        // An unknown block introducer.
        assert_eq!(
            make(
                ImageFormat::Gif,
                &still(&[0x99, 0x3B]),
                DecodeBudget::default()
            )
            .unwrap_err(),
            Skip::Decode
        );
        // An extension whose sub-block runs past the end.
        assert_eq!(
            make(
                ImageFormat::Gif,
                &still(&[0x21, 0xF9, 0x40, 1, 2]),
                DecodeBudget::default()
            )
            .unwrap_err(),
            Skip::Decode
        );
        // An image descriptor cut short.
        assert_eq!(
            make(
                ImageFormat::Gif,
                &still(&[0x2C, 0, 0]),
                DecodeBudget::default()
            )
            .unwrap_err(),
            Skip::Decode
        );
    }

    #[test]
    fn animated_gif_is_skipped() {
        let frame = || image::Frame::new(RgbaImage::from_pixel(800, 10, Rgba([255, 0, 0, 255])));
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            enc.encode_frames([frame(), frame()]).unwrap();
        }
        assert_eq!(
            make(ImageFormat::Gif, &out, DecodeBudget::default()).unwrap_err(),
            Skip::Animated
        );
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
        let variants = make(ImageFormat::Gif, &out, DecodeBudget::default()).unwrap();
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0].w, 640);
    }

    #[test]
    fn animated_webp_is_skipped() {
        let mut b = fixtures::webp(2000, 1000);
        b[20] |= 0x02;
        assert_eq!(
            make(ImageFormat::Webp, &b, DecodeBudget::default()).unwrap_err(),
            Skip::Animated
        );
    }

    #[test]
    fn too_many_pixels_is_refused_before_decoding() {
        // Header only: a decode would fail with `Decode`.
        let b = fixtures::jpeg(8000, 6000);
        assert_eq!(
            make(ImageFormat::Jpeg, &b, DecodeBudget::default()).unwrap_err(),
            Skip::TooManyPixels
        );
    }

    #[test]
    fn garbage_after_header_is_decode() {
        let mut png = fixtures::png(1000, 800);
        png.extend(std::iter::repeat_n(0xA5, 4096));
        assert_eq!(
            make(ImageFormat::Png, &png, DecodeBudget::default()).unwrap_err(),
            Skip::Decode
        );
        let mut jpeg = fixtures::jpeg(1000, 800);
        jpeg.truncate(jpeg.len() - 2);
        jpeg.extend(std::iter::repeat_n(0xA5, 4096));
        assert_eq!(
            make(ImageFormat::Jpeg, &jpeg, DecodeBudget::default()).unwrap_err(),
            Skip::Decode
        );
        assert_eq!(
            make(ImageFormat::Jpeg, b"nothing", DecodeBudget::default()).unwrap_err(),
            Skip::Decode
        );
    }
}
