//! JPEG: the segments before the image data, the end of the image, and
//! the copy without metadata segments.

use super::CleanError;
use super::exif::{orientation_segment, tiff_orientation};

/// The orientation (Exif tag 0x0112) of a JPEG, from its first Exif block;
/// `None` when there is none or the file cannot be read.
pub(crate) fn jpeg_orientation(bytes: &[u8]) -> Option<u16> {
    let (segments, _) = jpeg_segments(bytes).ok()?;
    segments
        .iter()
        .find_map(|s| s.exif(bytes))
        .and_then(tiff_orientation)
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

pub(super) fn clean_jpeg(bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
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
