//! Metadata removal: a byte-level rewrite of an image file that drops the
//! blocks which can hold a location, a camera serial or editing history,
//! without decoding or re-encoding the picture.
//!
//! - **JPEG:** drops APP1 (Exif, XMP), APP13 (IPTC/Photoshop), APP2 other
//!   than `ICC_PROFILE` chunks, and COM. When the Exif block held an
//!   orientation from 2 to 8, a minimal Exif block with only that tag
//!   (0x0112) takes its place, so the picture still shows upright.
//! - **PNG:** drops `eXIf`, `tEXt`, `zTXt`, `iTXt` and `tIME` chunks.
//! - **WebP:** drops `EXIF` and `XMP ` chunks, clears their VP8X flags and
//!   writes the RIFF size again.
//! - **GIF:** drops comment extensions; application extensions (looping)
//!   stay.
//!
//! Everything else is copied byte for byte, the image data included.
//! Bytes after the image's end (JPEG EOI, PNG IEND, GIF trailer, RIFF
//! size) are dropped: phones append videos, second pictures and vendor
//! blocks there. A file whose structure is cut short or does not parse is
//! [`CleanError::Malformed`], a JPEG without EOI included; a PNG, GIF or
//! WebP that ends at a block boundary without its end marker is accepted.

use crate::services::images::ImageFormat;

/// Why a file cannot be cleaned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CleanError {
    /// The file's blocks cannot be read: cut short, a length past the end,
    /// or not the format it was sniffed as.
    #[error("malformed image")]
    Malformed,
}

/// The bytes of `bytes` (a `format` file) without its metadata blocks. An
/// ICO is returned unchanged.
pub(crate) fn clean(format: ImageFormat, bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
    match format {
        ImageFormat::Jpeg => clean_jpeg(bytes),
        ImageFormat::Png => clean_png(bytes),
        ImageFormat::Webp => clean_webp(bytes),
        ImageFormat::Gif => clean_gif(bytes),
        ImageFormat::Ico => Ok(bytes.to_vec()),
    }
}

/// The orientation (Exif tag 0x0112) of a JPEG, from its first Exif block;
/// `None` when there is none or the file cannot be read.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the variants worker reads it to turn pictures upright"
    )
)]
pub(crate) fn jpeg_orientation(bytes: &[u8]) -> Option<u16> {
    let (segments, _) = jpeg_segments(bytes).ok()?;
    segments
        .iter()
        .find_map(|s| s.exif(bytes))
        .and_then(tiff_orientation)
}

/// One TIFF IFD entry: tag, type, count, and the value or offset bytes.
pub(crate) type IfdEntry = (u16, u16, u32, [u8; 4]);

/// The entries of IFD0 of a TIFF block (as found in an Exif block):
/// `(tag, type, count, value or offset)`, the value bytes as stored (in
/// the block's byte order). `None` when the header or any entry is cut
/// short.
pub(crate) fn ifd0_entries(tiff: &[u8]) -> Option<Vec<IfdEntry>> {
    let le = tiff_is_le(tiff)?;
    let u16_at = |o: usize| {
        let b = tiff.get(o..o.checked_add(2)?)?;
        Some(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |o: usize| {
        let b = tiff.get(o..o.checked_add(4)?)?;
        let b = [b[0], b[1], b[2], b[3]];
        Some(if le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd = usize::try_from(u32_at(4)?).ok()?;
    let count = u16_at(ifd)?;
    (0..usize::from(count))
        .map(|n| {
            let at = ifd.checked_add(2 + 12 * n)?;
            let value = tiff.get(at.checked_add(8)?..at.checked_add(12)?)?;
            Some((
                u16_at(at)?,
                u16_at(at + 2)?,
                u32_at(at + 4)?,
                [value[0], value[1], value[2], value[3]],
            ))
        })
        .collect()
}

/// `true` for a little-endian TIFF block (`II`), `false` for big-endian
/// (`MM`), `None` otherwise.
fn tiff_is_le(tiff: &[u8]) -> Option<bool> {
    match tiff.get(..2)? {
        b"II" => Some(true),
        b"MM" => Some(false),
        _ => None,
    }
}

/// The orientation tag (0x0112, one SHORT) of a TIFF block's IFD0.
fn tiff_orientation(tiff: &[u8]) -> Option<u16> {
    let le = tiff_is_le(tiff)?;
    let (_, _, _, v) = ifd0_entries(tiff)?
        .into_iter()
        .find(|&(tag, kind, count, _)| tag == 0x0112 && kind == 3 && count >= 1)?;
    Some(if le {
        u16::from_le_bytes([v[0], v[1]])
    } else {
        u16::from_be_bytes([v[0], v[1]])
    })
}

/// One JPEG segment before the image data: `bytes[start..end]` is the
/// segment with any fill bytes before its marker.
struct Segment {
    marker: u8,
    start: usize,
    end: usize,
    /// Where the payload (after the length) starts; `end` for a marker
    /// without a length.
    data: usize,
}

impl Segment {
    fn payload<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        &bytes[self.data..self.end]
    }

    /// The TIFF block of an APP1 Exif segment.
    fn exif<'a>(&self, bytes: &'a [u8]) -> Option<&'a [u8]> {
        if self.marker != 0xE1 {
            return None;
        }
        self.payload(bytes).strip_prefix(b"Exif\0\0")
    }
}

/// The segments of a JPEG up to its first SOS (start of scan) or EOI
/// marker, and the offset of that marker: from there on everything is
/// image data, copied as it is.
fn jpeg_segments(bytes: &[u8]) -> Result<(Vec<Segment>, usize), CleanError> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return Err(CleanError::Malformed);
    }
    let mut segments = Vec::new();
    let mut i = 2;
    loop {
        let start = i;
        while bytes.get(i) == Some(&0xFF) && bytes.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        if bytes.get(i) != Some(&0xFF) {
            return Err(CleanError::Malformed);
        }
        let marker = *bytes.get(i + 1).ok_or(CleanError::Malformed)?;
        match marker {
            0xD9 | 0xDA => return Ok((segments, start)),
            0x01 | 0xD0..=0xD8 => {
                segments.push(Segment {
                    marker,
                    start,
                    end: i + 2,
                    data: i + 2,
                });
                i += 2;
            }
            _ => {
                let len = bytes
                    .get(i + 2..i + 4)
                    .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
                    .ok_or(CleanError::Malformed)?;
                if len < 2 || i + 2 + len > bytes.len() {
                    return Err(CleanError::Malformed);
                }
                segments.push(Segment {
                    marker,
                    start,
                    end: i + 2 + len,
                    data: i + 4,
                });
                i += 2 + len;
            }
        }
    }
}

/// An APP1 Exif segment with only IFD0 tag 0x0112 (big-endian).
fn orientation_segment(orientation: u16) -> Vec<u8> {
    let mut s = vec![0xFF, 0xE1, 0x00, 0x22];
    s.extend_from_slice(b"Exif\0\0MM\x00\x2a\x00\x00\x00\x08\x00\x01");
    s.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
    s.extend_from_slice(&orientation.to_be_bytes());
    s.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    s
}

/// The end of a JPEG's image (just after its EOI marker), reading from
/// `i`, the first SOS or EOI marker: marker segments are skipped by their
/// length, entropy-coded data up to the next marker (`FF 00` byte
/// stuffing, `FF D0`–`FF D7` restart markers and `FF` fill bytes are
/// data). Whatever follows EOI (a motion-photo video, a second picture,
/// vendor trailers) is not part of the image.
fn jpeg_image_end(bytes: &[u8], mut i: usize) -> Result<usize, CleanError> {
    loop {
        if bytes.get(i) != Some(&0xFF) {
            // Entropy-coded data, up to the next marker.
            loop {
                match (bytes.get(i), bytes.get(i + 1)) {
                    (Some(0xFF), Some(0x00 | 0xD0..=0xD7)) => i += 2,
                    (Some(0xFF), Some(0xFF)) => i += 1,
                    (Some(0xFF), Some(_)) => break,
                    (Some(_), _) => i += 1,
                    (None, _) => return Err(CleanError::Malformed),
                }
            }
        }
        while bytes.get(i) == Some(&0xFF) && bytes.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        let marker = *bytes.get(i + 1).ok_or(CleanError::Malformed)?;
        match marker {
            0xD9 => return Ok(i + 2),
            0x01 | 0xD0..=0xD8 => i += 2,
            _ => {
                let len = bytes
                    .get(i + 2..i + 4)
                    .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
                    .ok_or(CleanError::Malformed)?;
                if len < 2 || i + 2 + len > bytes.len() {
                    return Err(CleanError::Malformed);
                }
                i += 2 + len;
            }
        }
    }
}

fn clean_jpeg(bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
    let (segments, scan) = jpeg_segments(bytes)?;
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..2]);
    let mut exif_seen = false;
    for s in &segments {
        let drop = match s.marker {
            0xE1 | 0xED | 0xFE => true,
            0xE2 => !s.payload(bytes).starts_with(b"ICC_PROFILE\0"),
            _ => false,
        };
        if !drop {
            out.extend_from_slice(&bytes[s.start..s.end]);
            continue;
        }
        // The first Exif block gives way to one with the orientation only.
        if !exif_seen && let Some(tiff) = s.exif(bytes) {
            exif_seen = true;
            if let Some(o @ 2..=8) = tiff_orientation(tiff) {
                out.extend(orientation_segment(o));
            }
        }
    }
    out.extend_from_slice(&bytes[scan..jpeg_image_end(bytes, scan)?]);
    Ok(out)
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn clean_png(bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
    if !bytes.starts_with(PNG_SIGNATURE) {
        return Err(CleanError::Malformed);
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(PNG_SIGNATURE);
    let mut i = PNG_SIGNATURE.len();
    while i < bytes.len() {
        let head = bytes.get(i..i + 8).ok_or(CleanError::Malformed)?;
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let kind = &head[4..8];
        let end = usize::try_from(len)
            .ok()
            .and_then(|l| i.checked_add(12)?.checked_add(l))
            .filter(|&end| end <= bytes.len())
            .ok_or(CleanError::Malformed)?;
        if !matches!(kind, b"eXIf" | b"tEXt" | b"zTXt" | b"iTXt" | b"tIME") {
            out.extend_from_slice(&bytes[i..end]);
        }
        if kind == b"IEND" {
            break;
        }
        i = end;
    }
    Ok(out)
}

fn clean_webp(bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(CleanError::Malformed);
    }
    let declared = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let limit = usize::try_from(declared)
        .ok()
        .and_then(|d| d.checked_add(8))
        .map_or(bytes.len(), |l| l.min(bytes.len()));
    let mut out = Vec::with_capacity(limit);
    out.extend_from_slice(&bytes[..12]);
    let mut i = 12;
    while i < limit {
        let head = bytes.get(i..i + 8).filter(|_| i + 8 <= limit);
        let head = head.ok_or(CleanError::Malformed)?;
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        let data_end = usize::try_from(size)
            .ok()
            .and_then(|s| (i + 8).checked_add(s))
            .filter(|&e| e <= limit)
            .ok_or(CleanError::Malformed)?;
        // Chunks are padded to an even size, the pad byte inside the
        // RIFF size.
        let end = data_end + (data_end - i) % 2;
        if end > limit {
            return Err(CleanError::Malformed);
        }
        match &head[..4] {
            b"EXIF" | b"XMP " => {}
            b"VP8X" => {
                let at = out.len();
                out.extend_from_slice(&bytes[i..end]);
                if data_end > i + 8 {
                    out[at + 8] &= !(0x08 | 0x04);
                }
            }
            _ => out.extend_from_slice(&bytes[i..end]),
        }
        i = end;
    }
    let size = u32::try_from(out.len() - 8).map_err(|_| CleanError::Malformed)?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Ok(out)
}

/// The end of the GIF data sub-blocks starting at `i` (after the empty
/// block that closes them).
fn gif_sub_blocks_end(bytes: &[u8], mut i: usize) -> Result<usize, CleanError> {
    loop {
        let n = usize::from(*bytes.get(i).ok_or(CleanError::Malformed)?);
        i += 1 + n;
        if n == 0 {
            return Ok(i);
        }
        if i > bytes.len() {
            return Err(CleanError::Malformed);
        }
    }
}

/// Bytes of a GIF colour table given a packed field with its flag in bit 7.
fn gif_colour_table(packed: u8) -> usize {
    if packed & 0x80 == 0 {
        0
    } else {
        3 << ((packed & 7) + 1)
    }
}

fn clean_gif(bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
    if bytes.len() < 13 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Err(CleanError::Malformed);
    }
    let mut i = 13 + gif_colour_table(bytes[10]);
    if i > bytes.len() {
        return Err(CleanError::Malformed);
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..i]);
    while i < bytes.len() {
        match bytes[i] {
            0x21 => {
                let label = *bytes.get(i + 1).ok_or(CleanError::Malformed)?;
                let end = gif_sub_blocks_end(bytes, i + 2)?;
                if label != 0xFE {
                    out.extend_from_slice(&bytes[i..end]);
                }
                i = end;
            }
            0x2C => {
                let packed = *bytes.get(i + 9).ok_or(CleanError::Malformed)?;
                // Descriptor, local colour table, LZW code size, data.
                let end = gif_sub_blocks_end(bytes, i + 10 + gif_colour_table(packed) + 1)?;
                out.extend_from_slice(&bytes[i..end]);
                i = end;
            }
            0x3B => {
                out.push(0x3B);
                break;
            }
            _ => return Err(CleanError::Malformed),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod samples;

#[cfg(test)]
pub(crate) mod tests {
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
}
