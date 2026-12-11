//! Writes the test pictures of `scripts/bench-variants.sh`:
//! `cargo run --example bench_image -- <kind> <out> [width height]`.
//!
//! Kinds (the 40 MP ones are 7744 x 5164, just under the 40 megapixel
//! decode budget):
//! - `jpeg`: 40 MP RGB JPEG, quality 85, about 10 MiB, or `width height`
//!   (5164 x 7744: a portrait stored upright);
//! - `jpeg-916`: a 40 MP 9:16 portrait JPEG (4743 x 8433), the tallest
//!   usual shape the default budget admits;
//! - `jpeg-exif6`: the 40 MP JPEG with Exif orientation 6, shown portrait
//!   (as most phones and cameras store a portrait photo);
//! - `png-rgba`: 40 MP 8-bit RGBA PNG (smooth, so it stays under the
//!   20 MiB upload limit; the decoded size is what counts), or
//!   `width height` (the bench uses the largest the budget admits);
//! - `webp`: 40 MP lossy WebP (no alpha), quality 80;
//! - `big`: a 2800 x 2400 RGB PNG of random pixels, about 19 MiB: an upload
//!   near the 20 MiB limit, sent while a 40 MP decode runs.
//!
//! The 40 MP RGB pictures are a colour gradient with a fine deterministic
//! texture, so the files have a photo-like size rather than a flat one.

use std::io::BufWriter;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};

const W: u32 = 7744;
const H: u32 = 5164;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(kind), Some(out)) = (args.next(), args.next().map(PathBuf::from)) else {
        bail!(
            "usage: bench_image <jpeg|jpeg-916|jpeg-exif6|png-rgba|webp|big> <out> [width height]"
        );
    };
    let mut size = args.map(|a| a.parse::<u32>());
    let (pw, ph) = (
        size.next().transpose()?.unwrap_or(W),
        size.next().transpose()?.unwrap_or(H),
    );
    let create = || {
        std::fs::File::create(&out)
            .map(BufWriter::new)
            .with_context(|| format!("cannot create {}", out.display()))
    };
    let (w, h) = match kind.as_str() {
        "jpeg" => {
            JpegEncoder::new_with_quality(create()?, 85)
                .encode(&textured(pw, ph), pw, ph, ExtendedColorType::Rgb8)
                .context("cannot encode the JPEG")?;
            (pw, ph)
        }
        "jpeg-916" => {
            let (w, h) = (4743, 8433);
            JpegEncoder::new_with_quality(create()?, 85)
                .encode(&textured(w, h), w, h, ExtendedColorType::Rgb8)
                .context("cannot encode the JPEG")?;
            (w, h)
        }
        "jpeg-exif6" => {
            let mut jpeg = Vec::new();
            JpegEncoder::new_with_quality(&mut jpeg, 85)
                .encode(&textured(W, H), W, H, ExtendedColorType::Rgb8)
                .context("cannot encode the JPEG")?;
            // An APP1 Exif segment with only IFD0 tag 0x0112 = 6, right
            // after SOI.
            let mut data = jpeg[..2].to_vec();
            data.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x22]);
            data.extend_from_slice(b"Exif\0\0MM\x00\x2a\x00\x00\x00\x08\x00\x01");
            data.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
            data.extend_from_slice(&[0x00, 0x06, 0, 0, 0, 0, 0, 0]);
            data.extend_from_slice(&jpeg[2..]);
            std::fs::write(&out, &data)
                .with_context(|| format!("cannot write {}", out.display()))?;
            (W, H)
        }
        "png-rgba" => {
            PngEncoder::new(create()?)
                .write_image(&smooth_rgba(pw, ph), pw, ph, ExtendedColorType::Rgba8)
                .context("cannot encode the PNG")?;
            (pw, ph)
        }
        "webp" => {
            let pixels = textured(W, H);
            let encoded = webp::Encoder::from_rgb(&pixels, W, H).encode(80.0);
            std::fs::write(&out, &*encoded)
                .with_context(|| format!("cannot write {}", out.display()))?;
            (W, H)
        }
        "big" => {
            let (w, h) = (2800, 2400);
            PngEncoder::new(create()?)
                .write_image(&random(w, h), w, h, ExtendedColorType::Rgb8)
                .context("cannot encode the PNG")?;
            (w, h)
        }
        _ => bail!("unknown kind {kind}: jpeg, jpeg-916, jpeg-exif6, png-rgba, webp or big"),
    };
    println!("{} ({w} x {h})", out.display());
    Ok(())
}

/// RGB: a gradient with a texture of +-16 on each channel.
fn textured(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        for x in 0..width {
            // A small integer hash gives the texture.
            let h = (x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77)).rotate_left(13);
            let noise = i32::try_from(h % 33).unwrap_or(0) - 16;
            let channel = |base: u32| -> u8 {
                let v = i32::try_from(base).unwrap_or(0) + noise;
                u8::try_from(v.clamp(0, 255)).unwrap_or(0)
            };
            pixels.push(channel(x * 255 / width));
            pixels.push(channel(y * 255 / height));
            pixels.push(channel(((x + y) * 255 / (width + height)) ^ 0x40));
        }
    }
    pixels
}

/// RGBA: smooth gradients, alpha across the width.
fn smooth_rgba(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let byte = |v: u32| u8::try_from(v).unwrap_or(u8::MAX);
            pixels.push(byte(x * 255 / width));
            pixels.push(byte(y * 255 / height));
            pixels.push(byte((x + y) * 255 / (width + height)));
            pixels.push(byte(64 + x * 191 / width));
        }
    }
    pixels
}

/// RGB: random bytes (xorshift), which PNG cannot compress.
fn random(width: u32, height: u32) -> Vec<u8> {
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    (0..width as usize * height as usize * 3)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[3]
        })
        .collect()
}
