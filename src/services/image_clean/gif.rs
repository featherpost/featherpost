//! GIF: the copy without comment extensions.

use super::CleanError;

/// The end of the GIF data sub-blocks starting at `i` (after the empty
/// block that closes them).
pub(crate) fn gif_sub_blocks_end(bytes: &[u8], mut i: usize) -> Result<usize, CleanError> {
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
pub(crate) fn gif_colour_table(packed: u8) -> usize {
    if packed & 0x80 == 0 {
        0
    } else {
        3 << ((packed & 7) + 1)
    }
}

pub(super) fn clean_gif(bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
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
