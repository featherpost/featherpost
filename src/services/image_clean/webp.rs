//! WebP: the copy without `EXIF` and `XMP ` chunks, VP8X flags cleared.

use super::CleanError;

pub(super) fn clean_webp(bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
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
