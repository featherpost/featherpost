//! Reading a picture: header checks, decoding under the budget, and
//! turning a resized copy upright.

use std::io::Cursor;

use fast_image_resize::images::Image;
use fast_image_resize::{MulDiv, PixelType};
use image::metadata::Orientation;
use image::{ColorType, DynamicImage, ImageDecoder, ImageReader, Limits, RgbImage, RgbaImage};

use super::{DecodeBudget, Skip};
use crate::services::images::ImageFormat;

/// `side × num / den`, rounded, at least 1.
pub(super) fn scaled(side: u32, num: u32, den: u32) -> u32 {
    let v = (u64::from(side) * u64::from(num) * 2 + u64::from(den)) / (u64::from(den) * 2);
    u32::try_from(v).unwrap_or(u32::MAX).max(1)
}

/// The Exif orientation of a JPEG (none for the other formats).
pub(super) fn orientation_of(format: ImageFormat, bytes: &[u8]) -> Orientation {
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
pub(super) fn quarter_turn(orientation: Orientation) -> bool {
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
pub(super) fn is_animated(format: ImageFormat, bytes: &[u8]) -> Result<bool, Skip> {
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
pub(super) fn decode(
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
pub(super) fn decoder(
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
pub(super) fn work_peak(w: u32, h: u32, color: ColorType, (dw, dh): (u32, u32)) -> u64 {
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

/// A resized `image` (premultiplied when `alpha`, see [`make`]) back to
/// plain alpha and turned upright.
pub(super) fn upright(
    image: &Image<'_>,
    alpha: bool,
    orientation: Orientation,
) -> Result<DynamicImage, Skip> {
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
