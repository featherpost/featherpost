//! PNG: the copy without metadata chunks.

use super::CleanError;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

pub(super) fn clean_png(bytes: &[u8]) -> Result<Vec<u8>, CleanError> {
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
