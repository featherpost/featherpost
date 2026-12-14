//! Which link targets a document may carry.

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LinkKind {
    /// `http`/`https`.
    External,
    /// `mailto`, `/path` or `#fragment`.
    Other,
}

/// Classify an (already trimmed) URL, or `None` if it is not allowed.
/// Shared with the Markdown importer, which keeps exactly the links this
/// renderer keeps.
pub(crate) fn link_kind(url: &str) -> Option<LinkKind> {
    // Browsers delete tabs and newlines inside URLs, so "/\t/x" would become
    // the external "//x". No control character is ever needed in a link.
    if url.chars().any(char::is_control) {
        return None;
    }
    if url.starts_with('#')
        || (url.starts_with('/') && !url.starts_with("//") && !url.starts_with("/\\"))
    {
        return Some(LinkKind::Other);
    }
    let (scheme, _) = url.split_once(':')?;
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https"
            if url[scheme.len()..].starts_with("://") && url.len() > scheme.len() + 3 =>
        {
            Some(LinkKind::External)
        }
        "mailto" => Some(LinkKind::Other),
        _ => None,
    }
}
