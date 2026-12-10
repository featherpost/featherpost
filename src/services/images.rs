//! Image files as bytes: the format by magic number and the dimensions from
//! the header (`imagesize`; nothing is decoded). Shared by the site images
//! (logo, icon) and the media store, which each apply their own rules.

/// A format one of the image stores accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
    Ico,
}

impl ImageFormat {
    pub fn content_type(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::Ico => "image/x-icon",
        }
    }

    /// The extension a stored file of this format gets.
    pub fn ext(&self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Ico => "ico",
        }
    }

    /// The format stored under `content_type`.
    pub fn from_content_type(content_type: &str) -> Option<ImageFormat> {
        [Self::Png, Self::Jpeg, Self::Gif, Self::Webp, Self::Ico]
            .into_iter()
            .find(|f| f.content_type() == content_type)
    }
}

/// The format the bytes start with, by magic number; `None` for anything
/// else (SVG and other text included).
pub fn sniff(bytes: &[u8]) -> Option<ImageFormat> {
    match imagesize::image_type(bytes).ok()? {
        imagesize::ImageType::Png => Some(ImageFormat::Png),
        imagesize::ImageType::Jpeg => Some(ImageFormat::Jpeg),
        imagesize::ImageType::Gif => Some(ImageFormat::Gif),
        imagesize::ImageType::Webp => Some(ImageFormat::Webp),
        imagesize::ImageType::Ico => Some(ImageFormat::Ico),
        _ => None,
    }
}

/// Width and height from the header (an ICO's largest square entry);
/// `None` when the header cannot be read.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if matches!(imagesize::image_type(bytes), Ok(imagesize::ImageType::Ico)) {
        return largest_ico_entry(bytes);
    }
    let size = imagesize::blob_size(bytes).ok()?;
    Some((
        u32::try_from(size.width).ok()?,
        u32::try_from(size.height).ok()?,
    ))
}

/// The largest square entry of an ICO directory (a side byte of 0 means
/// 256). `None` when the directory is cut short or has no square entry.
fn largest_ico_entry(bytes: &[u8]) -> Option<(u32, u32)> {
    let count = usize::from(u16::from_le_bytes([*bytes.get(4)?, *bytes.get(5)?]));
    let side = |b: u8| if b == 0 { 256 } else { u32::from(b) };
    let mut best: Option<u32> = None;
    for i in 0..count {
        let entry = bytes.get(6 + 16 * i..6 + 16 * i + 16)?;
        let (w, h) = (side(entry[0]), side(entry[1]));
        if w == h && best.is_none_or(|b| w > b) {
            best = Some(w);
        }
    }
    best.map(|s| (s, s))
}

/// Longest stored original file name, in characters.
const MAX_NAME_CHARS: usize = 200;

/// The last path part of an uploaded name, without control characters,
/// trimmed and cut to 200 characters; `"image"` when nothing is left.
pub(crate) fn file_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    let cut: String = last
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    if cut.trim().is_empty() {
        "image".to_string()
    } else {
        cut
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Tiny image headers for tests: enough bytes for the format and size.

    pub fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    pub fn jpeg(w: u16, h: u16) -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08];
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9]);
        b
    }

    pub fn gif(w: u16, h: u16) -> Vec<u8> {
        let mut b = b"GIF89a".to_vec();
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&[0, 0, 0, 0x3B]);
        b
    }

    pub fn webp(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"RIFF\x1a\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00".to_vec();
        b.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        b.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        b
    }

    /// An ICO directory with one square entry per side (256 is stored as 0).
    pub fn ico(sides: &[u32]) -> Vec<u8> {
        let mut b = vec![0, 0, 1, 0];
        b.extend_from_slice(&(sides.len() as u16).to_le_bytes());
        for (i, &s) in sides.iter().enumerate() {
            let v = if s >= 256 { 0 } else { s as u8 };
            b.extend_from_slice(&[v, v, 0, 0, 1, 0, 32, 0]);
            b.extend_from_slice(&40u32.to_le_bytes());
            b.extend_from_slice(&((6 + 16 * sides.len() + 40 * i) as u32).to_le_bytes());
        }
        b.resize(b.len() + 40 * sides.len(), 0);
        b
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn sniffs_by_magic_number() {
        assert_eq!(sniff(&png(1, 1)), Some(ImageFormat::Png));
        assert_eq!(sniff(&jpeg(1, 1)), Some(ImageFormat::Jpeg));
        assert_eq!(sniff(&gif(1, 1)), Some(ImageFormat::Gif));
        assert_eq!(sniff(&webp(1, 1)), Some(ImageFormat::Webp));
        assert_eq!(sniff(&ico(&[16])), Some(ImageFormat::Ico));
        assert_eq!(sniff(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"), None);
        assert_eq!(sniff(b""), None);
    }

    #[test]
    fn reads_dimensions() {
        assert_eq!(dimensions(&png(7, 9)), Some((7, 9)));
        assert_eq!(dimensions(&jpeg(7, 9)), Some((7, 9)));
        assert_eq!(dimensions(&gif(7, 9)), Some((7, 9)));
        assert_eq!(dimensions(&webp(7, 9)), Some((7, 9)));
        assert_eq!(dimensions(&ico(&[16, 48])), Some((48, 48)));
        assert_eq!(dimensions(b"nothing"), None);
    }

    #[test]
    fn content_types_round_trip() {
        for f in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::Webp,
            ImageFormat::Ico,
        ] {
            assert_eq!(ImageFormat::from_content_type(f.content_type()), Some(f));
        }
    }
}
