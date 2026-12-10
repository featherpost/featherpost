//! The URL form of a stored image: `/media/<aa>/<sha256>.<ext>`, where
//! `<sha256>` is the lowercase hex SHA-256 of the uploaded bytes, `<aa>` its
//! first two characters and `<ext>` one of `png`, `jpg`, `gif`, `webp`;
//! its WebP variants are `/media/<aa>/<sha256>-<w>.webp`, `<w>` one of the
//! variant widths (640, 1280, 1920).
//!
//! Pure string rules shared by the renderer (which image sources it keeps),
//! the sanitiser, the media service (references, stored paths) and the
//! route that serves the files.

/// Where stored images are served.
pub const MEDIA_PREFIX: &str = "/media/";

/// The extensions a stored image may have.
pub const MEDIA_EXTENSIONS: &[&str] = &["png", "jpg", "gif", "webp"];

/// The URL of the stored file `path` (`aa/<sha256>.<ext>`).
pub fn media_url(path: &str) -> String {
    format!("{MEDIA_PREFIX}{path}")
}

/// The stored path (`aa/<sha256>.<ext>`) of a media URL, when `src` is
/// exactly of that form; `None` for anything else (no query, fragment,
/// surrounding space or other case).
pub fn parse_media_url(src: &str) -> Option<&str> {
    let path = src.strip_prefix(MEDIA_PREFIX)?;
    valid_media_path(path).then_some(path)
}

/// The widths a variant file may have (`services::variants` makes them).
pub const VARIANT_WIDTHS: [u32; 3] = [640, 1280, 1920];

/// The stored path of the `w` px wide WebP variant of the stored file
/// `path` (`aa/<sha256>.<ext>` → `aa/<sha256>-<w>.webp`).
pub fn variant_path(path: &str, w: u32) -> String {
    let stem = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    format!("{stem}-{w}.webp")
}

/// `^[0-9a-f]{2}/[0-9a-f]{64}\.(png|jpg|gif|webp)$` with the folder equal
/// to the first two characters of the hash: a stored original, the only
/// form content (post bodies, references) may name.
pub fn valid_media_path(path: &str) -> bool {
    split_path(path).is_some_and(|(_, width)| width.is_none())
}

/// What `/media/…` serves: an original ([`valid_media_path`]) or one of its
/// variants, `^[0-9a-f]{2}/[0-9a-f]{64}-(640|1280|1920)\.webp$`.
pub fn valid_served_path(path: &str) -> bool {
    split_path(path).is_some()
}

/// The hash and, for a variant, its width of a served path.
fn split_path(path: &str) -> Option<(&str, Option<&str>)> {
    let (folder, file) = path.split_once('/')?;
    let (name, ext) = file.split_once('.')?;
    let (hash, width) = match name.split_once('-') {
        None => (name, None),
        Some((hash, width)) => {
            let known = VARIANT_WIDTHS.iter().any(|w| w.to_string() == width);
            if !known || ext != "webp" {
                return None;
            }
            (hash, Some(width))
        }
    };
    let hex = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let ok = folder.len() == 2
        && hash.len() == 64
        && hex(hash)
        && hash.starts_with(folder)
        && MEDIA_EXTENSIONS.contains(&ext);
    ok.then_some((hash, width))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "ab0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcd";

    #[test]
    fn exact_form_only() {
        assert_eq!(SHA.len(), 64);
        for ext in MEDIA_EXTENSIONS {
            let path = format!("ab/{SHA}.{ext}");
            assert!(valid_media_path(&path), "{path}");
            assert_eq!(parse_media_url(&media_url(&path)), Some(path.as_str()));
        }
        for bad in [
            format!("cd/{SHA}.png"),
            format!("AB/{SHA}.png"),
            format!("ab/{}.png", SHA.to_uppercase()),
            format!("ab/{SHA}.PNG"),
            format!("ab/{SHA}.jpeg"),
            format!("ab/{SHA}.svg"),
            format!("ab/{SHA}.png.png"),
            format!("ab/{SHA}"),
            format!("ab/{}.png", &SHA[..63]),
            format!("ab/{SHA}0.png"),
            format!("ab/ab/{SHA}.png"),
            format!("../{SHA}.png"),
            format!("a/{SHA}.png"),
            format!("abc/{SHA}.png"),
            format!("ab/{}.png", SHA.replacen('0', "g", 1)),
            String::new(),
        ] {
            assert!(!valid_media_path(&bad), "{bad}");
        }
        let url = format!("/media/ab/{SHA}.png");
        for bad in [
            format!("{url}?x"),
            format!("{url}#x"),
            format!(" {url}"),
            format!("//media/ab/{SHA}.png"),
            format!("media/ab/{SHA}.png"),
            format!("https://x.y{url}"),
        ] {
            assert_eq!(parse_media_url(&bad), None, "{bad}");
        }
    }

    #[test]
    fn variant_names() {
        for ext in MEDIA_EXTENSIONS {
            let original = format!("ab/{SHA}.{ext}");
            for w in [640, 1280, 1920] {
                let variant = variant_path(&original, w);
                assert_eq!(variant, format!("ab/{SHA}-{w}.webp"));
                assert!(valid_served_path(&variant), "{variant}");
                // Content may only name originals: a variant pins no row.
                assert!(!valid_media_path(&variant), "{variant}");
                assert_eq!(parse_media_url(&media_url(&variant)), None);
            }
        }
        for bad in [
            format!("ab/{SHA}-641.webp"),
            format!("ab/{SHA}-0640.webp"),
            format!("ab/{SHA}-640.png"),
            format!("ab/{SHA}-640.jpg"),
            format!("ab/{SHA}-640.WEBP"),
            format!("ab/{SHA}-640"),
            format!("ab/{SHA}-.webp"),
            format!("ab/{SHA}-640-640.webp"),
            format!("ab/{SHA}_640.webp"),
            format!("cd/{SHA}-640.webp"),
            format!("ab/{}-640.webp", &SHA[..63]),
        ] {
            assert!(!valid_served_path(&bad), "{bad}");
        }
        for ext in MEDIA_EXTENSIONS {
            assert!(valid_served_path(&format!("ab/{SHA}.{ext}")));
        }
    }
}
