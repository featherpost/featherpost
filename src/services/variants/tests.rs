//! Tests of the variants and of recompressing an original.

use super::decode::{scaled, work_peak};
use super::make::Variant;
use super::*;
use crate::services::image_clean::orientation_segment;
use crate::services::images::ImageFormat;
use crate::services::images::fixtures;
use image::ColorType;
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
