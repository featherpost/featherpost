//! Why a theme was refused ([`ThemeLoadError`]), and a minijinja error or
//! a byte offset turned into the file and line it names.

use minijinja::Error;

/// Why a theme was refused: the file at fault and the line, when known, a
/// message for the admin and the sample render that failed, if any (shown
/// as `path: line N: message [sample: …]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeLoadError {
    /// Path inside the theme, e.g. `templates/post.html`.
    pub path: Option<String>,
    /// 1-based line in `path`.
    pub line: Option<u32>,
    pub message: String,
    /// The sample render that failed: `<label>, <lang>[, options: …]`.
    pub sample: Option<String>,
}

impl ThemeLoadError {
    /// An error about the theme as a whole.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            path: None,
            line: None,
            message: message.into(),
            sample: None,
        }
    }

    /// An error about the file at `path`.
    pub fn at(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: Some(path.into()),
            ..Self::new(message)
        }
    }

    /// An error about line `line` of the file at `path`.
    pub(super) fn at_line(
        path: impl Into<String>,
        line: Option<u32>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            line,
            ..Self::at(path, message)
        }
    }

    /// A TOML error in the file at `path` (source `src`), with the line of
    /// the parser's span when it has one. A missing field of the top table
    /// is reported over the whole document (`0..len`) or, by `toml` 1.x, as
    /// the empty span `0..0`: neither points at a line, so there is none.
    pub(super) fn toml(path: &str, src: &str, err: &toml::de::Error) -> Self {
        let line = err
            .span()
            .filter(|span| span.start != 0 || (span.end != 0 && span.end != src.len()))
            .map(|span| line_of(src, span.start.min(src.len())));
        Self::at_line(path, line, err.message())
    }
}

impl std::fmt::Display for ThemeLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(path) = &self.path {
            write!(f, "{path}: ")?;
        }
        if let Some(line) = self.line {
            write!(f, "line {line}: ")?;
        }
        f.write_str(&self.message)?;
        if let Some(sample) = &self.sample {
            write!(f, " [sample: {sample}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for ThemeLoadError {}

/// A minijinja compile or render error as a [`ThemeLoadError`]: the
/// template minijinja names (else `fallback`), the line and the cause. An
/// error raised inside an included template arrives wrapped in the
/// including one's; the innermost named error is the one reported.
pub(super) fn jinja_error(err: &Error, fallback: &str) -> ThemeLoadError {
    let mut innermost = err;
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        if let Some(inner) = cause.downcast_ref::<Error>()
            && inner.name().is_some()
        {
            innermost = inner;
        }
        source = cause.source();
    }
    let err = innermost;
    let path = err
        .name()
        .map(|name| format!("templates/{name}"))
        .unwrap_or_else(|| fallback.to_string());
    let mut message = match err.detail() {
        Some(detail) => format!("{}: {detail}", err.kind()),
        None => err.kind().to_string(),
    };
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        message.push_str(&format!(" ({cause})"));
        source = cause.source();
    }
    let line = err.line().and_then(|line| u32::try_from(line).ok());
    ThemeLoadError::at_line(path, line, message)
}

/// The 1-based line of byte offset `at` in `src`.
pub(super) fn line_of(src: &str, at: usize) -> u32 {
    let lines = src.as_bytes()[..at].iter().filter(|&&b| b == b'\n').count();
    u32::try_from(lines + 1).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_display_names_the_path() {
        let err = ThemeLoadError::at("templates/post.html", "unknown variable");
        assert_eq!(err.to_string(), "templates/post.html: unknown variable");
        let err = ThemeLoadError::new("no theme.toml");
        assert_eq!(err.to_string(), "no theme.toml");
    }

    #[test]
    fn display_puts_line_and_sample_around_the_message() {
        let err = ThemeLoadError {
            path: Some("templates/a.html".into()),
            line: Some(7),
            message: "boom".into(),
            sample: Some("tag page, vi".into()),
        };
        assert_eq!(
            err.to_string(),
            "templates/a.html: line 7: boom [sample: tag page, vi]"
        );
        let err = ThemeLoadError {
            path: None,
            line: Some(2),
            message: "boom".into(),
            sample: None,
        };
        assert_eq!(err.to_string(), "line 2: boom");
    }
}
