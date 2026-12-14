//! The Exif (TIFF) block of a JPEG: its IFD0 entries, the orientation,
//! and the minimal block that keeps only the orientation.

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
pub(super) fn tiff_orientation(tiff: &[u8]) -> Option<u16> {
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

/// An APP1 Exif segment with only IFD0 tag 0x0112 (big-endian).
pub(crate) fn orientation_segment(orientation: u16) -> Vec<u8> {
    let mut s = vec![0xFF, 0xE1, 0x00, 0x22];
    s.extend_from_slice(b"Exif\0\0MM\x00\x2a\x00\x00\x00\x08\x00\x01");
    s.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
    s.extend_from_slice(&orientation.to_be_bytes());
    s.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    s
}
