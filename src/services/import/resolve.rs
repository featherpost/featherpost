//! Image references of the entry file resolved against the session's
//! files: local (by path, then by file name), external, missing or
//! refused.

use std::collections::{HashMap, HashSet};

use unicode_normalization::UnicodeNormalization;

use crate::render::doc::{self, LinkKind};
use crate::render::markdown::ImageRef;

use super::entry::is_image_name;

/// How one image reference resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Resolution {
    /// A file of the session (`case`: matched ignoring case).
    Local {
        path: String,
        case: bool,
    },
    External(String),
    /// Not in the session; `resolved` is where it would be.
    Missing {
        resolved: Option<String>,
    },
    UnsupportedType,
    UnsupportedSource,
}

/// The session's files, for resolving references.
pub(super) struct FileIndex<'a> {
    exact: HashSet<&'a str>,
    /// Lower-case path → paths.
    lower: HashMap<String, Vec<&'a str>>,
    /// Lower-case file name → paths.
    by_name: HashMap<String, Vec<&'a str>>,
    /// No file is in a folder: the files were picked one by one, so their
    /// folders were lost.
    flat: bool,
}

impl<'a> FileIndex<'a> {
    pub(super) fn new(files: &'a [String]) -> Self {
        let mut index = Self {
            exact: HashSet::new(),
            lower: HashMap::new(),
            by_name: HashMap::new(),
            flat: files.iter().all(|f| !f.contains('/')),
        };
        for f in files {
            index.exact.insert(f);
            index.lower.entry(f.to_lowercase()).or_default().push(f);
            let name = f.rsplit('/').next().unwrap_or(f).to_lowercase();
            index.by_name.entry(name).or_default().push(f);
        }
        index
    }
}

/// Decode `%XX` escapes once; the input is kept when the result is not
/// UTF-8.
pub(super) fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 3 <= b.len()
            && let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Whether `s` starts with a URL scheme (`data:`, `file:`, `C:`…).
pub(super) fn has_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

pub(super) fn is_http(s: &str) -> bool {
    let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// `path` joined to the folder `base` with `.`, `..` and empty segments
/// resolved; `None` when it climbs above the root.
pub(super) fn normalize(base: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = if path.starts_with('/') {
        Vec::new()
    } else {
        base.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            seg => parts.push(seg),
        }
    }
    Some(parts.join("/"))
}

/// The folder of a path (`""` at the root).
pub(super) fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Resolve an image reference against the session's files (spec rules).
pub(super) fn resolve(index: &FileIndex, entry_dir: &str, image: &ImageRef) -> Resolution {
    let raw = image.src.trim();
    let raw = raw
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(raw)
        .trim();
    if is_http(raw) {
        // Only what the renderer keeps is external; the rest would become
        // a missing image in the draft.
        return if image.wikilink || doc::link_kind(raw) != Some(LinkKind::External) {
            Resolution::UnsupportedSource
        } else {
            Resolution::External(raw.to_string())
        };
    }
    if raw.starts_with("//") || raw.starts_with("\\\\") || has_scheme(raw) {
        return Resolution::UnsupportedSource;
    }
    let path = raw.split(['?', '#']).next().unwrap_or("");
    let path: String = if image.wikilink {
        path.nfc().collect()
    } else {
        percent_decode(path).nfc().collect()
    };
    if path.trim().is_empty() {
        return Resolution::Missing { resolved: None };
    }
    let base = if image.wikilink { "" } else { entry_dir };
    let Some(resolved) = normalize(base, &path) else {
        return Resolution::UnsupportedSource;
    };
    if resolved.is_empty() {
        return Resolution::Missing { resolved: None };
    }
    if !is_image_name(&resolved) {
        return Resolution::UnsupportedType;
    }
    if image.wikilink {
        return resolve_by_name(index, &resolved);
    }
    if index.exact.contains(resolved.as_str()) {
        return Resolution::Local {
            path: resolved,
            case: false,
        };
    }
    if let Some([only]) = index.lower.get(&resolved.to_lowercase()).map(Vec::as_slice) {
        return Resolution::Local {
            path: only.to_string(),
            case: true,
        };
    }
    if index.flat
        && let Some((_, name)) = resolved.rsplit_once('/')
        && let Some(found) = resolve_flat(index, name)
    {
        return found;
    }
    Resolution::Missing {
        resolved: Some(resolved),
    }
}

/// In a flat upload, the one file named `name` (exact case first).
fn resolve_flat(index: &FileIndex, name: &str) -> Option<Resolution> {
    let candidates = index.by_name.get(&name.to_lowercase())?;
    let exact: Vec<&str> = candidates.iter().copied().filter(|p| *p == name).collect();
    match (exact.as_slice(), candidates.as_slice()) {
        ([only], _) => Some(Resolution::Local {
            path: only.to_string(),
            case: false,
        }),
        ([], [only]) => Some(Resolution::Local {
            path: only.to_string(),
            case: true,
        }),
        _ => None,
    }
}

/// `![[name]]`: a file of that name anywhere, the shortest path first;
/// exact case first, else ignoring case.
fn resolve_by_name(index: &FileIndex, name: &str) -> Resolution {
    let file = name.rsplit('/').next().unwrap_or(name).to_lowercase();
    let suffix = format!("/{name}");
    let candidates = index.by_name.get(&file).map(Vec::as_slice).unwrap_or(&[]);
    fn shortest(matches: Vec<&str>) -> Option<&str> {
        matches.into_iter().min_by_key(|p| (p.len(), *p))
    }
    let exact = candidates
        .iter()
        .copied()
        .filter(|p| *p == name || p.ends_with(&suffix))
        .collect();
    if let Some(p) = shortest(exact) {
        return Resolution::Local {
            path: p.to_string(),
            case: false,
        };
    }
    let (name_l, suffix_l) = (name.to_lowercase(), suffix.to_lowercase());
    let folded = candidates
        .iter()
        .copied()
        .filter(|p| {
            let l = p.to_lowercase();
            l == name_l || l.ends_with(&suffix_l)
        })
        .collect();
    match shortest(folded) {
        Some(p) => Resolution::Local {
            path: p.to_string(),
            case: true,
        },
        None => Resolution::Missing {
            resolved: Some(name.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn references_resolve_inside_the_folder_only() {
        let files = paths(&[
            "notes/post.md",
            "notes/img/a.png",
            "img/root.png",
            "Pics/B.PNG",
            "deep/x/photo.jpg",
            "photo.jpg",
            "two/A.png",
            "two/a.PNG",
        ]);
        let index = FileIndex::new(&files);
        let r = |src: &str| {
            resolve(
                &index,
                "notes",
                &ImageRef {
                    src,
                    alt: "",
                    title: None,
                    wikilink: false,
                },
            )
        };
        let local = |p: &str, case| Resolution::Local {
            path: p.into(),
            case,
        };
        assert_eq!(r("img/a.png"), local("notes/img/a.png", false));
        assert_eq!(r("./img/./a.png?x=1#frag"), local("notes/img/a.png", false));
        assert_eq!(r("<img/a.png>"), local("notes/img/a.png", false));
        assert_eq!(r("%69mg/a.png"), local("notes/img/a.png", false));
        assert_eq!(r("/img/root.png"), local("img/root.png", false));
        assert_eq!(r("../img/root.png"), local("img/root.png", false));
        assert_eq!(r("../pics/b.png"), local("Pics/B.PNG", true));
        assert_eq!(r("../../x.png"), Resolution::UnsupportedSource);
        assert_eq!(r("/../x.png"), Resolution::UnsupportedSource);
        assert_eq!(r("data:image/png;base64,x"), Resolution::UnsupportedSource);
        assert_eq!(r("file:///etc/x.png"), Resolution::UnsupportedSource);
        assert_eq!(r("//host/x.png"), Resolution::UnsupportedSource);
        assert_eq!(
            r("HTTPS://e.example/x.png"),
            Resolution::External("HTTPS://e.example/x.png".into())
        );
        // An http(s) URL the renderer would not keep (a control character,
        // no host) is unsupported, as the draft shows it as missing.
        assert_eq!(
            r("https://e.example/a\tb.png"),
            Resolution::UnsupportedSource
        );
        assert_eq!(r("https://"), Resolution::UnsupportedSource);
        assert_eq!(r("pic.svg"), Resolution::UnsupportedType);
        assert_eq!(r("pic"), Resolution::UnsupportedType);
        assert_eq!(
            r("gone.png"),
            Resolution::Missing {
                resolved: Some("notes/gone.png".into())
            }
        );
        // Two files equal but for case: no unique match.
        assert_eq!(
            r("../TWO/a.png"),
            Resolution::Missing {
                resolved: Some("TWO/a.png".into())
            }
        );
        assert_eq!(r(""), Resolution::Missing { resolved: None });

        let w = |src: &str| {
            resolve(
                &index,
                "notes",
                &ImageRef {
                    src,
                    alt: "",
                    title: None,
                    wikilink: true,
                },
            )
        };
        assert_eq!(w("photo.jpg"), local("photo.jpg", false));
        assert_eq!(w("x/photo.jpg"), local("deep/x/photo.jpg", false));
        assert_eq!(w("B.png"), local("Pics/B.PNG", true));
        assert_eq!(
            w("none.png"),
            Resolution::Missing {
                resolved: Some("none.png".into())
            }
        );
    }

    #[test]
    fn flat_uploads_match_folder_references_by_file_name() {
        // "Choose files" sends the picked files without their folders.
        let files = paths(&["post.md", "do.png", "Xanh.JPG"]);
        let index = FileIndex::new(&files);
        let r = |src: &str| {
            resolve(
                &index,
                "",
                &ImageRef {
                    src,
                    alt: "",
                    title: None,
                    wikilink: false,
                },
            )
        };
        assert_eq!(
            r("anh/do.png"),
            Resolution::Local {
                path: "do.png".into(),
                case: false
            }
        );
        assert_eq!(
            r("./anh/xanh.jpg"),
            Resolution::Local {
                path: "Xanh.JPG".into(),
                case: true
            }
        );
        assert_eq!(
            r("anh/gone.png"),
            Resolution::Missing {
                resolved: Some("anh/gone.png".into())
            }
        );
        // Leaving the upload is still refused.
        assert_eq!(r("../do.png"), Resolution::UnsupportedSource);

        // An upload with folders keeps the folder rules.
        let files = paths(&["post.md", "do.png", "img/x.png"]);
        let index = FileIndex::new(&files);
        let image = ImageRef {
            src: "anh/do.png",
            alt: "",
            title: None,
            wikilink: false,
        };
        assert_eq!(
            resolve(&index, "", &image),
            Resolution::Missing {
                resolved: Some("anh/do.png".into())
            }
        );
    }

    #[test]
    fn percent_decoding_is_done_once() {
        assert_eq!(percent_decode("a%20b%2541"), "a b%41");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        assert_eq!(percent_decode("%ff"), "%ff");
    }
}
