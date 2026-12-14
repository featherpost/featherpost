//! Tests of the metadata removal, through [`clean`](super::clean): every
//! format with its metadata blocks, cut files and trailing data.

use super::samples;
use super::*;
use crate::services::images::{dimensions, sniff};

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// A TIFF block with IFD0 holding a Make string, the orientation when
/// given, and a GPS IFD pointer with a GPS IFD when `gps` is true.
fn tiff(big_endian: bool, orientation: Option<u16>, gps: bool) -> Vec<u8> {
    let u16b = |v: u16| {
        if big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let u32b = |v: u32| {
        if big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let make = b"SECRET-CAMERA\0";
    let count = 1 + u16::from(orientation.is_some()) + u16::from(gps);
    let ifd_end = 8 + 2 + 12 * u32::from(count) + 4;
    let make_at = ifd_end;
    let gps_at = make_at + make.len() as u32;
    let mut t = if big_endian {
        b"MM\x00\x2a".to_vec()
    } else {
        b"II\x2a\x00".to_vec()
    };
    t.extend_from_slice(&u32b(8));
    t.extend_from_slice(&u16b(count));
    // Make (ASCII), at an offset.
    t.extend_from_slice(&u16b(0x010F));
    t.extend_from_slice(&u16b(2));
    t.extend_from_slice(&u32b(make.len() as u32));
    t.extend_from_slice(&u32b(make_at));
    if let Some(o) = orientation {
        t.extend_from_slice(&u16b(0x0112));
        t.extend_from_slice(&u16b(3));
        t.extend_from_slice(&u32b(1));
        t.extend_from_slice(&u16b(o));
        t.extend_from_slice(&[0, 0]);
    }
    if gps {
        t.extend_from_slice(&u16b(0x8825));
        t.extend_from_slice(&u16b(4));
        t.extend_from_slice(&u32b(1));
        t.extend_from_slice(&u32b(gps_at));
    }
    t.extend_from_slice(&u32b(0));
    t.extend_from_slice(make);
    if gps {
        // GPS IFD: GPSLatitudeRef "N", then the text "GPS" to search for.
        t.extend_from_slice(&u16b(1));
        t.extend_from_slice(&u16b(0x0001));
        t.extend_from_slice(&u16b(2));
        t.extend_from_slice(&u32b(2));
        t.extend_from_slice(b"N\0\0\0");
        t.extend_from_slice(&u32b(0));
        t.extend_from_slice(b"GPS-48.8584N");
    }
    t
}

fn exif(t: Vec<u8>) -> Vec<u8> {
    let mut a = b"Exif\0\0".to_vec();
    a.extend(t);
    a
}

fn xmp() -> Vec<u8> {
    let mut a = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    a.extend_from_slice(b"<x:xmpmeta><exif:GPSLatitude>48,51N</exif:GPSLatitude></x:xmpmeta>");
    a
}

fn icc() -> Vec<u8> {
    let mut a = b"ICC_PROFILE\0\x01\x01".to_vec();
    a.extend_from_slice(b"fake-colour-profile");
    a
}

/// The sample JPEG with `segments` (marker, data) inserted after its
/// APP0 (JFIF) segment.
fn jpeg_with(segments: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let base = samples::JPEG;
    assert_eq!(&base[..4], &[0xFF, 0xD8, 0xFF, 0xE0]);
    let app0_end = 4 + usize::from(u16::from_be_bytes([base[4], base[5]]));
    let mut b = base[..app0_end].to_vec();
    for (marker, data) in segments {
        b.extend_from_slice(&[0xFF, *marker]);
        b.extend_from_slice(&((data.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(data);
    }
    b.extend_from_slice(&base[app0_end..]);
    b
}

/// Everything of a JPEG from its first SOS marker.
fn scan(bytes: &[u8]) -> &[u8] {
    let at = bytes.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    &bytes[at..]
}

/// The sample JPEG with Exif (orientation 6, GPS), XMP, IPTC, an ICC
/// profile, another APP2 block and a comment.
pub(crate) fn all_metadata_jpeg(big_endian: bool) -> Vec<u8> {
    jpeg_with(&[
        (0xE1, exif(tiff(big_endian, Some(6), true))),
        (0xE1, xmp()),
        (0xED, b"Photoshop 3.0\0SECRET-IPTC".to_vec()),
        (0xE2, icc()),
        (0xE2, b"MPF\0SECRET-MPF".to_vec()),
        (0xFE, b"SECRET-COMMENT".to_vec()),
    ])
}

fn assert_no_secrets(out: &[u8]) {
    for needle in [
        &b"SECRET"[..],
        b"GPS",
        b"xmpmeta",
        b"Photoshop",
        b"tEXt",
        b"eXIf",
        b"iTXt",
        b"zTXt",
        b"tIME",
        b"XMP ",
    ] {
        assert!(
            !contains(out, needle),
            "{} left",
            String::from_utf8_lossy(needle)
        );
    }
}

#[test]
fn jpeg_metadata_is_removed_and_orientation_and_colour_kept() {
    for big_endian in [false, true] {
        let input = all_metadata_jpeg(big_endian);
        assert_eq!(jpeg_orientation(&input), Some(6));
        let out = clean(ImageFormat::Jpeg, &input).unwrap();
        assert_no_secrets(&out);
        assert_eq!(sniff(&out), Some(ImageFormat::Jpeg));
        assert_eq!(dimensions(&out), Some((8, 6)));
        assert!(contains(&out, b"ICC_PROFILE\0\x01\x01fake-colour-profile"));
        assert_eq!(scan(&out), scan(samples::JPEG), "image data unchanged");
        assert_eq!(jpeg_orientation(&out), Some(6));
        // The new Exif block holds the orientation and nothing else.
        let at = out.windows(6).position(|w| w == b"Exif\0\0").unwrap();
        let entries = ifd0_entries(&out[at + 6..]).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].0, entries[0].1, entries[0].2), (0x0112, 3, 1));
        // Cleaning again changes nothing.
        assert_eq!(clean(ImageFormat::Jpeg, &out).unwrap(), out);
    }
}

#[test]
fn jpeg_without_exif_comes_out_byte_identical() {
    assert_eq!(
        clean(ImageFormat::Jpeg, samples::JPEG).unwrap(),
        samples::JPEG
    );
    let with_icc = jpeg_with(&[(0xE2, icc())]);
    assert_eq!(clean(ImageFormat::Jpeg, &with_icc).unwrap(), with_icc);
    assert_eq!(jpeg_orientation(samples::JPEG), None);
}

#[test]
fn jpeg_orientation_one_or_none_leaves_no_exif_block() {
    for orientation in [None, Some(1)] {
        let input = jpeg_with(&[(0xE1, exif(tiff(false, orientation, true)))]);
        assert_eq!(jpeg_orientation(&input), orientation);
        let out = clean(ImageFormat::Jpeg, &input).unwrap();
        assert_eq!(out, samples::JPEG);
        assert_eq!(jpeg_orientation(&out), None);
    }
    // A value no viewer knows is dropped too.
    let odd = jpeg_with(&[(0xE1, exif(tiff(false, Some(9), false)))]);
    assert_eq!(clean(ImageFormat::Jpeg, &odd).unwrap(), samples::JPEG);
    // An Exif block that does not parse is dropped; the file is fine.
    let broken = jpeg_with(&[(0xE1, exif(b"XX\x2a\x00junk".to_vec()))]);
    assert_eq!(jpeg_orientation(&broken), None);
    assert_eq!(clean(ImageFormat::Jpeg, &broken).unwrap(), samples::JPEG);
}

#[test]
fn truncated_or_foreign_jpeg_is_malformed() {
    let input = all_metadata_jpeg(false);
    // Inside the length of the first inserted segment (APP0 ends at 20).
    for cut in [21, 22, 23, 40] {
        assert_eq!(
            clean(ImageFormat::Jpeg, &input[..cut]),
            Err(CleanError::Malformed),
            "cut at {cut}"
        );
    }
    assert_eq!(
        clean(ImageFormat::Jpeg, b"\x89PNG\r\n\x1a\n"),
        Err(CleanError::Malformed)
    );
    assert_eq!(clean(ImageFormat::Jpeg, b""), Err(CleanError::Malformed));
    // A segment length below 2.
    let mut bad = samples::JPEG.to_vec();
    bad[4..6].copy_from_slice(&[0, 1]);
    assert_eq!(clean(ImageFormat::Jpeg, &bad), Err(CleanError::Malformed));
    // Garbage where a marker should be.
    let mut bad = samples::JPEG.to_vec();
    bad[20] = 0x00;
    assert_eq!(clean(ImageFormat::Jpeg, &bad), Err(CleanError::Malformed));
    assert_eq!(jpeg_orientation(&input[..30]), None);
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut c = (data.len() as u32).to_be_bytes().to_vec();
    c.extend_from_slice(kind);
    c.extend_from_slice(data);
    // The CRC is not checked by the cleaner; any value will do.
    c.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    c
}

/// The sample PNG with `chunks` inserted after IHDR.
fn png_with(chunks: &[Vec<u8>]) -> Vec<u8> {
    let base = samples::PNG;
    let ihdr_end = 8 + 12 + 13;
    assert_eq!(&base[12..16], b"IHDR");
    let mut b = base[..ihdr_end].to_vec();
    for c in chunks {
        b.extend_from_slice(c);
    }
    b.extend_from_slice(&base[ihdr_end..]);
    b
}

#[test]
fn png_metadata_chunks_are_removed() {
    let kept = [
        png_chunk(b"iCCP", b"icc\0\0fake-profile"),
        png_chunk(b"gAMA", &45455u32.to_be_bytes()),
        png_chunk(b"pHYs", &[0, 0, 11, 19, 0, 0, 11, 19, 1]),
    ];
    let dropped = [
        png_chunk(b"eXIf", &tiff(false, Some(6), true)),
        png_chunk(b"tEXt", b"Comment\0SECRET-TEXT"),
        png_chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x:xmpmeta/>"),
        png_chunk(b"zTXt", b"Author\0\0SECRET-Z"),
        png_chunk(b"tIME", &[7, 234, 12, 11, 0, 0, 0]),
    ];
    let input = png_with(&[
        kept[0].clone(),
        dropped[0].clone(),
        dropped[1].clone(),
        kept[1].clone(),
        dropped[2].clone(),
        dropped[3].clone(),
        dropped[4].clone(),
        kept[2].clone(),
    ]);
    let out = clean(ImageFormat::Png, &input).unwrap();
    assert_no_secrets(&out);
    assert_eq!(out, png_with(&kept));
    assert_eq!(sniff(&out), Some(ImageFormat::Png));
    assert_eq!(dimensions(&out), Some((8, 6)));
    assert_eq!(clean(ImageFormat::Png, samples::PNG).unwrap(), samples::PNG);
}

#[test]
fn truncated_png_is_malformed() {
    let input = png_with(&[png_chunk(b"tEXt", b"Comment\0SECRET")]);
    for cut in [3, 9, 36, 40, 50] {
        assert_eq!(
            clean(ImageFormat::Png, &input[..cut]),
            Err(CleanError::Malformed),
            "cut at {cut}"
        );
    }
}

fn riff_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut c = kind.to_vec();
    c.extend_from_slice(&(data.len() as u32).to_le_bytes());
    c.extend_from_slice(data);
    if data.len() % 2 == 1 {
        c.push(0);
    }
    c
}

fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = chunks.concat();
    let mut b = b"RIFF".to_vec();
    b.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
    b.extend_from_slice(b"WEBP");
    b.extend(body);
    b
}

fn vp8x(flags: u8) -> Vec<u8> {
    let mut d = vec![flags, 0, 0, 0];
    d.extend_from_slice(&7u32.to_le_bytes()[..3]);
    d.extend_from_slice(&5u32.to_le_bytes()[..3]);
    riff_chunk(b"VP8X", &d)
}

#[test]
fn webp_metadata_chunks_are_removed_and_flags_cleared() {
    // The sample's single VP8 chunk.
    let vp8 = samples::WEBP[12..].to_vec();
    assert_eq!(&vp8[..4], b"VP8 ");
    let iccp = riff_chunk(b"ICCP", b"fake-profile");
    // 0x20 ICC, 0x08 EXIF, 0x04 XMP.
    let input = riff(&[
        vp8x(0x20 | 0x08 | 0x04),
        iccp.clone(),
        vp8.clone(),
        riff_chunk(b"EXIF", &tiff(false, Some(6), true)),
        riff_chunk(b"XMP ", b"<x:xmpmeta>SECRET-XMP</x:xmpmeta>!"),
    ]);
    let out = clean(ImageFormat::Webp, &input).unwrap();
    assert_no_secrets(&out);
    assert_eq!(out, riff(&[vp8x(0x20), iccp, vp8]));
    assert_eq!(
        u32::from_le_bytes([out[4], out[5], out[6], out[7]]) as usize,
        out.len() - 8
    );
    assert_eq!(out[20] & (0x08 | 0x04), 0);
    assert_eq!(sniff(&out), Some(ImageFormat::Webp));
    assert_eq!(dimensions(&out), Some((8, 6)));
    assert_eq!(
        clean(ImageFormat::Webp, samples::WEBP).unwrap(),
        samples::WEBP
    );
}

#[test]
fn truncated_webp_is_malformed() {
    let input = riff(&[
        vp8x(0x08),
        riff_chunk(b"EXIF", &tiff(false, None, true)),
        samples::WEBP[12..].to_vec(),
    ]);
    for cut in [4, 11, 14, 25, 40] {
        assert_eq!(
            clean(ImageFormat::Webp, &input[..cut]),
            Err(CleanError::Malformed),
            "cut at {cut}"
        );
    }
    assert_eq!(
        clean(ImageFormat::Webp, b"RIFF\0\0\0\0AVI LIST"),
        Err(CleanError::Malformed)
    );
}

fn gif_comment(text: &[u8]) -> Vec<u8> {
    let mut c = vec![0x21, 0xFE];
    for part in text.chunks(255) {
        c.push(part.len() as u8);
        c.extend_from_slice(part);
    }
    c.push(0);
    c
}

/// Splits the sample GIF after its global colour table, before the
/// graphic control extension and image descriptor.
fn gif_parts() -> (&'static [u8], &'static [u8]) {
    let base = samples::GIF;
    let flags = base[10];
    assert!(flags & 0x80 != 0);
    let at = 13 + (3 << ((flags & 7) + 1));
    assert_eq!(&base[at..at + 2], &[0x21, 0xF9]);
    (&base[..at], &base[at..])
}

#[test]
fn gif_comments_are_removed_and_looping_kept() {
    let (head, images) = gif_parts();
    let looping = [
        &[0x21, 0xFF, 0x0B][..],
        b"NETSCAPE2.0",
        &[0x03, 0x01, 0x00, 0x00, 0x00],
    ]
    .concat();
    let long_comment: Vec<u8> = b"SECRET-".repeat(60);
    let input = [
        head,
        &gif_comment(b"SECRET-COMMENT"),
        &looping,
        &gif_comment(&long_comment),
        images,
    ]
    .concat();
    // A comment after the image too, before the trailer.
    let mut input = input;
    let trailer = input.pop().unwrap();
    assert_eq!(trailer, 0x3B);
    input.extend(gif_comment(b"SECRET-LATE"));
    input.push(0x3B);

    let out = clean(ImageFormat::Gif, &input).unwrap();
    assert_no_secrets(&out);
    assert_eq!(out, [head, &looping, images].concat());
    assert_eq!(sniff(&out), Some(ImageFormat::Gif));
    assert_eq!(dimensions(&out), Some((8, 6)));
    assert_eq!(clean(ImageFormat::Gif, samples::GIF).unwrap(), samples::GIF);
}

#[test]
fn truncated_gif_is_malformed() {
    let (head, images) = gif_parts();
    let input = [head, &gif_comment(b"SECRET"), images].concat();
    // In the comment, in the graphic control extension, in the image
    // descriptor, in the image data.
    for cut in [
        5,
        12,
        head.len() + 3,
        head.len() + 12,
        head.len() + 22,
        input.len() - 4,
    ] {
        assert_eq!(
            clean(ImageFormat::Gif, &input[..cut]),
            Err(CleanError::Malformed),
            "cut at {cut}"
        );
    }
}

/// Bytes a phone may append after the image (a motion-photo MP4).
fn trailer() -> Vec<u8> {
    b"\0\0\0\x18ftypmp42\0\0\0\0GPS-48.8584N SECRET-VIDEO\xFF\xD9".to_vec()
}

#[test]
fn data_after_the_jpeg_end_is_dropped() {
    let input = [&all_metadata_jpeg(false)[..], &trailer()].concat();
    let out = clean(ImageFormat::Jpeg, &input).unwrap();
    assert_no_secrets(&out);
    assert!(out.ends_with(&[0xFF, 0xD9]));
    assert_eq!(scan(&out), scan(samples::JPEG));
    let plain = [samples::JPEG, &trailer()].concat();
    assert_eq!(clean(ImageFormat::Jpeg, &plain).unwrap(), samples::JPEG);
}

#[test]
fn jpeg_scan_data_is_read_to_the_real_end_marker() {
    // The sample up to the end of its SOS segment.
    let sos = samples::JPEG
        .windows(2)
        .position(|w| w == [0xFF, 0xDA])
        .unwrap();
    let sos_len = usize::from(u16::from_be_bytes([
        samples::JPEG[sos + 2],
        samples::JPEG[sos + 3],
    ]));
    let header = &samples::JPEG[..sos + 2 + sos_len];
    let image = [
        header,
        // Byte stuffing, restart markers and fill bytes are data.
        b"\x12\xFF\x00\x34\xFF\xD3\x56\xFF\xFF\xD4\x00",
        // A second scan, after a table whose bytes hold FF D9.
        b"\xFF\xC4\x00\x06\x10\x00\xFF\xD9",
        &header[sos..],
        b"\x77\xFF\x00\xFF\xD9",
    ]
    .concat();
    assert_eq!(clean(ImageFormat::Jpeg, &image).unwrap(), image);
    let with_trailer = [&image[..], &trailer()].concat();
    assert_eq!(clean(ImageFormat::Jpeg, &with_trailer).unwrap(), image);
}

#[test]
fn jpeg_without_an_end_marker_is_malformed() {
    let cut = &samples::JPEG[..samples::JPEG.len() - 2];
    assert_eq!(clean(ImageFormat::Jpeg, cut), Err(CleanError::Malformed));
    let stuffed_end = [cut, b"\xFF\x00"].concat();
    assert_eq!(
        clean(ImageFormat::Jpeg, &stuffed_end),
        Err(CleanError::Malformed)
    );
    // A marker segment in the scan that runs past the end.
    let long = [cut, b"\xFF\xC4\x00\x40\x00"].concat();
    assert_eq!(clean(ImageFormat::Jpeg, &long), Err(CleanError::Malformed));
}

#[test]
fn data_after_the_png_gif_and_webp_end_is_dropped() {
    for (format, base) in [
        (ImageFormat::Png, samples::PNG),
        (ImageFormat::Gif, samples::GIF),
        (ImageFormat::Webp, samples::WEBP),
    ] {
        let input = [base, &trailer()].concat();
        let out = clean(format, &input).unwrap();
        assert_eq!(out, base, "{format:?}");
    }
}

#[test]
fn webp_padding_past_the_riff_size_is_malformed() {
    // An odd-sized last chunk whose pad byte the RIFF size leaves out.
    let mut body = samples::WEBP[12..].to_vec();
    body.extend_from_slice(b"ICCP\x03\x00\x00\x00abc");
    let mut input = b"RIFF".to_vec();
    input.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
    input.extend_from_slice(b"WEBP");
    input.extend(body);
    assert_eq!(clean(ImageFormat::Webp, &input), Err(CleanError::Malformed));
    // With the pad byte (and the size counting it) it is fine.
    let mut padded = input.clone();
    padded.push(0);
    let size = (padded.len() - 8) as u32;
    padded[4..8].copy_from_slice(&size.to_le_bytes());
    assert_eq!(clean(ImageFormat::Webp, &padded).unwrap(), padded);
}

#[test]
fn ico_is_returned_unchanged() {
    let ico = crate::services::images::fixtures::ico(&[16]);
    assert_eq!(clean(ImageFormat::Ico, &ico).unwrap(), ico);
}

#[test]
fn the_header_fixtures_of_other_tests_still_clean() {
    use crate::services::images::fixtures::*;
    for (format, bytes) in [
        (ImageFormat::Png, png(5, 5)),
        (ImageFormat::Jpeg, jpeg(5, 5)),
        (ImageFormat::Gif, gif(5, 5)),
        (ImageFormat::Webp, webp(5, 5)),
    ] {
        let out = clean(format, &bytes).unwrap();
        assert_eq!(dimensions(&out), Some((5, 5)), "{format:?}");
    }
}

#[test]
fn reads_ifd0_entries_in_both_byte_orders() {
    for big_endian in [false, true] {
        let t = tiff(big_endian, Some(6), true);
        let tags: Vec<u16> = ifd0_entries(&t).unwrap().iter().map(|e| e.0).collect();
        assert_eq!(tags, [0x010F, 0x0112, 0x8825]);
        // Cut inside the last entry.
        assert_eq!(ifd0_entries(&t[..8 + 2 + 12 * 2 + 5]), None);
    }
    assert_eq!(ifd0_entries(b"XX\x2a\x00\x08\x00\x00\x00"), None);
    assert_eq!(ifd0_entries(b"II\x2b\x00\x08\x00\x00\x00\x00\x00"), None);
    let mut far = tiff(false, None, false);
    far[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(ifd0_entries(&far), None);
    assert_eq!(ifd0_entries(b"II"), None);
}
