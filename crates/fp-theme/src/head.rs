//! Where the blog's font links go in a page.

/// Byte offset of the first `</head>` (ASCII case-insensitive) that is not
/// inside an HTML comment, or `None` when the page has none.
pub fn find_head_end(html: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            i += 4 + html[i + 4..].find("-->")? + 3;
        } else if bytes[i..].len() >= 7 && bytes[i..i + 7].eq_ignore_ascii_case(b"</head>") {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::find_head_end;

    #[test]
    fn finds_the_first_head_end_outside_comments() {
        assert_eq!(find_head_end("<head></HEAD>"), Some(6));
        assert_eq!(find_head_end("<head><!-- </head> --></head>"), Some(22));
        assert_eq!(find_head_end("<head><!-- </head> -->"), None);
        assert_eq!(find_head_end("<head><!-- </head>"), None);
        assert_eq!(find_head_end("<p>no head</p>"), None);
    }
}
