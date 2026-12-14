//! Making the WebP variants of a stored image.

use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, MulDiv, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::metadata::Orientation;

use super::decode::{decode, is_animated, orientation_of, quarter_turn, scaled, upright};
use super::{DecodeBudget, MAX_DECODE_PIXELS, Skip, VARIANT_WIDTHS};
use crate::services::images::{self, ImageFormat};

/// WebP lossy quality of the variants.
pub(crate) const WEBP_QUALITY: f32 = 80.0;

/// One encoded variant.
#[derive(Debug)]
pub(crate) struct Variant {
    pub w: u32,
    pub h: u32,
    pub bytes: Vec<u8>,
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
