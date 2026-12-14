//! WebP variants of a stored image: smaller copies (640, 1280 and 1920 px
//! wide, only those narrower than the picture) for `srcset`.
//!
//! [`make`] is pure and blocking: bytes in, encoded variants out. The
//! header is checked before anything is decoded: the pixel budget, then
//! animation (an animated GIF or WebP keeps its original only). The
//! decode runs under `image::Limits`; a JPEG's Exif orientation is applied
//! so the variants are upright.

mod decode;
mod make;
mod shrink;
#[cfg(test)]
mod tests;

pub(crate) use decode::release_free_memory;
pub(crate) use make::make;
pub(crate) use shrink::{Shrink, decodable, shrink};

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
