//! A small attribute scanner for the report of an HTML import: the `src`
//! and `href` values of `img`, `script`, `link`, `source`, `video`,
//! `audio` and `a` tags of the entry page. Report only: it never decides
//! what is safe (an HTML post is isolated on the pages origin).

/// Tags whose `src`/`href` the scanner reads.
const TAGS: &[&str] = &["img", "script", "link", "source", "video", "audio", "a"];

/// One reference found in a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlRef {
    /// The lower-case tag name.
    pub tag: String,
    /// The attribute value, entities `&amp;` `&quot;` `&#39;` decoded,
    /// trimmed.
    pub value: String,
}

/// Most references read from one page.
const MAX_REFS: usize = 10_000;

/// The `src`/`href` values of the tags in [`TAGS`], in page order.
/// Comments are skipped; nothing else is interpreted.
pub fn scan(html: &[u8]) -> Vec<HtmlRef> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < html.len() && out.len() < MAX_REFS {
        if html[i] != b'<' {
            i += 1;
            continue;
        }
        if html[i..].starts_with(b"<!--") {
            i = find(html, i + 4, b"-->").map_or(html.len(), |p| p + 3);
            continue;
        }
        let name_start = i + 1;
        let mut j = name_start;
        while j < html.len() && html[j].is_ascii_alphanumeric() {
            j += 1;
        }
        if j == name_start {
            i += 1;
            continue;
        }
        let name = String::from_utf8_lossy(&html[name_start..j]).to_ascii_lowercase();
        let (attrs, end) = attributes(html, j);
        i = end;
        if !TAGS.contains(&name.as_str()) {
            continue;
        }
        for (key, value) in attrs {
            if key == "src" || key == "href" {
                let value = decode(value.trim());
                if !value.is_empty() {
                    out.push(HtmlRef {
                        tag: name.clone(),
                        value,
                    });
                }
            }
        }
    }
    out
}

fn find(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    hay.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// The attributes of a tag whose name ends at `start`, and the offset just
/// past its `>` (the end of the input when there is none).
fn attributes(html: &[u8], start: usize) -> (Vec<(String, String)>, usize) {
    let mut attrs = Vec::new();
    let mut i = start;
    loop {
        while i < html.len() && (html[i].is_ascii_whitespace() || html[i] == b'/') {
            i += 1;
        }
        if i >= html.len() {
            return (attrs, html.len());
        }
        if html[i] == b'>' {
            return (attrs, i + 1);
        }
        let key_start = i;
        while i < html.len()
            && !html[i].is_ascii_whitespace()
            && !matches!(html[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let key = String::from_utf8_lossy(&html[key_start..i]).to_ascii_lowercase();
        while i < html.len() && html[i].is_ascii_whitespace() {
            i += 1;
        }
        if html.get(i) != Some(&b'=') {
            if key.is_empty() {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < html.len() && html[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = match html.get(i) {
            Some(&q @ (b'"' | b'\'')) => {
                let end = html[i + 1..]
                    .iter()
                    .position(|&b| b == q)
                    .map_or(html.len(), |p| i + 1 + p);
                let v = String::from_utf8_lossy(&html[i + 1..end]).into_owned();
                i = (end + 1).min(html.len());
                v
            }
            _ => {
                let s = i;
                while i < html.len() && !html[i].is_ascii_whitespace() && html[i] != b'>' {
                    i += 1;
                }
                String::from_utf8_lossy(&html[s..i]).into_owned()
            }
        };
        attrs.push((key, value));
    }
}

fn decode(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(html: &str) -> Vec<(String, String)> {
        scan(html.as_bytes())
            .into_iter()
            .map(|r| (r.tag, r.value))
            .collect()
    }

    #[test]
    fn reads_src_and_href_of_known_tags() {
        let found = values(
            r#"<html><head><link rel=stylesheet href="css/a.css"><script src='js/x.js'></script>
            <!-- <img src="hidden.png"> --></head>
            <body><IMG SRC=img/a.png alt="x"><a href="https://e.example/?a=1&amp;b=2">x</a>
            <div src="no.png"></div><video src="v.mp4"><source src="//cdn.example/v.webm"></video>
            <img data-src="lazy.png"><img src=""></body>"#,
        );
        let expect = [
            ("link", "css/a.css"),
            ("script", "js/x.js"),
            ("img", "img/a.png"),
            ("a", "https://e.example/?a=1&b=2"),
            ("video", "v.mp4"),
            ("source", "//cdn.example/v.webm"),
        ];
        assert_eq!(
            found,
            expect
                .iter()
                .map(|(t, v)| (t.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn broken_markup_ends_safely() {
        for page in [
            "<",
            "<img",
            "<img src=\"x",
            "<!--",
            "<a href=",
            "< img src=x>",
            "<img src='a'",
        ] {
            let _ = scan(page.as_bytes());
        }
        assert_eq!(values("<img src='a'"), [("img".into(), "a".into())]);
    }
}
