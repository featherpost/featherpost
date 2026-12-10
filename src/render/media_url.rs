//! The URL form of a stored image: `/media/<aa>/<sha256>.<ext>`, where
//! `<sha256>` is the lowercase hex SHA-256 of the file's bytes, `<aa>` its
//! first two characters and `<ext>` one of `png`, `jpg`, `gif`, `webp`.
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

/// `^[0-9a-f]{2}/[0-9a-f]{64}\.(png|jpg|gif|webp)$` with the folder equal to
/// the first two characters of the hash.
pub fn valid_media_path(path: &str) -> bool {
    let Some((folder, file)) = path.split_once('/') else {
        return false;
    };
    let Some((hash, ext)) = file.split_once('.') else {
        return false;
    };
    let hex = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    folder.len() == 2
        && hash.len() == 64
        && hex(hash)
        && hash.starts_with(folder)
        && MEDIA_EXTENSIONS.contains(&ext)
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
}
