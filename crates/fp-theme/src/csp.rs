//! The Content Security Policies theme pages and theme assets are served
//! under. The server sends them on the public site; the theme kit's dev
//! server sends the same values, so a theme behaves locally as it will live.

/// Public pages run no script, and `script-src 'none'` blocks all of it, even
/// same-origin files. `'unsafe-inline'` styles are needed for the
/// colours and alignment the editor writes into post bodies; embeds may
/// only come from the two video hosts the editor allows.
pub const PUBLIC_CSP: &str = "default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; font-src 'self'; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'";

/// `Content-Security-Policy` of every theme asset.
pub const ASSET_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'";

/// The policy of every page of an HTML post when it is served from the
/// blog's own origin: sandboxed, so it never shares the blog's origin.
pub const SANDBOX_CSP: &str =
    "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'self'";

/// `base` with `frame_source` added to its `frame-src` (or a new
/// `frame-src` when it has none) and, when `script` is given, `script-src`
/// set to it; every other directive is unchanged.
pub fn extend_csp(base: &str, frame_source: &str, script: Option<&str>) -> String {
    let mut directives: Vec<String> = base.split("; ").map(str::to_string).collect();
    match directives.iter_mut().find(|d| d.starts_with("frame-src ")) {
        Some(frame) => {
            frame.push(' ');
            frame.push_str(frame_source);
        }
        None => directives.push(format!("frame-src {frame_source}")),
    }
    if let Some(script) = script {
        let value = format!("script-src {script}");
        match directives.iter_mut().find(|d| d.starts_with("script-src ")) {
            Some(existing) => *existing = value,
            None => directives.push(value),
        }
    }
    directives.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values the server sent before the library existed, copied from
    /// its sources; a change here changes every public response.
    #[test]
    fn the_policies_are_unchanged() {
        assert_eq!(
            PUBLIC_CSP,
            "default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; font-src 'self'; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'"
        );
        assert_eq!(
            ASSET_CSP,
            "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'"
        );
        assert_eq!(
            SANDBOX_CSP,
            "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'self'"
        );
    }

    #[test]
    fn csp_is_extended_in_place() {
        let base =
            "default-src 'self'; script-src 'none'; frame-src https://a.test; object-src 'none'";
        assert_eq!(
            extend_csp(base, "'self'", Some("'sha256-x'")),
            "default-src 'self'; script-src 'sha256-x'; frame-src https://a.test 'self'; object-src 'none'"
        );
        assert_eq!(
            extend_csp(base, "https://p.test", None),
            "default-src 'self'; script-src 'none'; frame-src https://a.test https://p.test; object-src 'none'"
        );
        assert_eq!(
            extend_csp("default-src 'none'", "'self'", Some("'sha256-x'")),
            "default-src 'none'; frame-src 'self'; script-src 'sha256-x'"
        );
    }
}
