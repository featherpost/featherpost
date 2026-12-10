//! Writes a large test JPEG for `scripts/bench-variants.sh`:
//! `cargo run --example bench_jpeg -- <out.jpg> [width height]`.
//! The default 7744 x 5164 is just under the 40 megapixel decode budget.
//! The picture is a colour gradient with a fine deterministic texture, so
//! the file has a photo-like size (about 10 MiB) rather than a flat one.

use std::io::BufWriter;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let Some(out) = args.next().map(PathBuf::from) else {
        bail!("usage: bench_jpeg <out.jpg> [width height]");
    };
    let mut size = args.map(|a| a.to_string_lossy().parse::<u32>());
    let width = size.next().transpose()?.unwrap_or(7744);
    let height = size.next().transpose()?.unwrap_or(5164);

    let mut pixels = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        for x in 0..width {
            // A small integer hash gives a texture of +-16 on each channel.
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

    let file =
        std::fs::File::create(&out).with_context(|| format!("cannot create {}", out.display()))?;
    JpegEncoder::new_with_quality(BufWriter::new(file), 85)
        .encode(&pixels, width, height, ExtendedColorType::Rgb8)
        .context("cannot encode the JPEG")?;
    println!("{} ({width} x {height})", out.display());
    Ok(())
}
