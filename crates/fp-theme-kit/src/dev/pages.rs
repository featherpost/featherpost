//! The pages `fpost-theme dev` builds itself, not from the theme: the kit page,
//! the error page and the placeholder in the HTML post's frame. They are
//! plain `format!` strings; everything they print from the theme or the
//! request goes through [`escape_html`].
//!
//! The pages are built with `write!` into a `String`, which cannot fail:
//! its `let _ =` drop a result that is always `Ok`.

use std::fmt::Write as _;

use fp_theme::{ColorScheme, OptionKind, SiteLanguage, Theme};

use super::Settings;

/// `text` safe inside HTML text and quoted attribute values.
pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Why the theme cannot be shown, as the error page prints it.
pub struct Problem {
    /// `templates/index.html:2`, `assets/x.css` or empty.
    pub location: String,
    pub message: String,
    /// The sample render that failed (`<label>, <lang>[, options: …]`).
    pub sample: Option<String>,
    /// The settings the page was asked with.
    pub settings: Option<String>,
    /// The line at fault, marked in `excerpt`.
    pub line: Option<u32>,
    /// Up to five lines around `line`.
    pub excerpt: Vec<(u32, String)>,
    /// Files the walk left out.
    pub skipped: Vec<String>,
}

impl Problem {
    /// `error: <location>: <message>[ in sample "<sample>"]`, for the
    /// terminal.
    pub fn one_line(&self) -> String {
        let mut line = String::from("error: ");
        if !self.location.is_empty() {
            line.push_str(&self.location);
            line.push_str(": ");
        }
        line.push_str(&self.message);
        if let Some(sample) = &self.sample {
            let _ = write!(line, " (in sample \"{sample}\")");
        }
        // One line, whatever the message holds.
        line.replace(['\n', '\r'], " ")
    }
}

/// `path:line`, `path` or empty.
pub fn location(path: Option<&str>, line: Option<u32>) -> String {
    match (path, line) {
        (Some(path), Some(line)) => format!("{path}:{line}"),
        (Some(path), None) => path.to_string(),
        (None, _) => String::new(),
    }
}

/// The lines `line - 2` to `line + 2` of a UTF-8 file.
pub fn excerpt(bytes: &[u8], line: u32) -> Vec<(u32, String)> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let first = line.saturating_sub(2).max(1);
    let last = line.saturating_add(2);
    text.lines()
        .zip(1u32..)
        .filter(|(_, n)| (first..=last).contains(n))
        .map(|(text, n)| (n, text.to_string()))
        .collect()
}

const STYLE: &str = "body{font:15px/1.5 system-ui,sans-serif;margin:0;padding:24px 32px;color:#15171c;background:#fff;max-width:960px}\
h1{font-size:20px;margin:0 0 16px}h2{font-size:16px;margin:24px 0 8px}\
code,pre{font:13px/1.5 ui-monospace,Menlo,Consolas,monospace}\
pre{background:#f6f7f9;border:1px solid #d9dce1;border-radius:6px;padding:8px 0;overflow-x:auto}\
pre span{display:block;padding:0 12px;white-space:pre}pre span.at{background:#fde8e8}\
.error{color:#b42318}.muted{color:#5c616b}\
ul{padding-left:20px}li{margin:2px 0}\
label{display:block;margin:8px 0 2px;font-weight:600}\
select,input{font:inherit;padding:4px 6px}button{font:inherit;padding:6px 14px;margin-top:16px;\
background:#15171c;color:#fff;border:0;border-radius:6px;cursor:pointer}\
@media (prefers-color-scheme:dark){body{background:#15171c;color:#f2f3f5}\
pre{background:#1f2229;border-color:#343842}pre span.at{background:#4a1d1d}\
.error{color:#f97066}.muted{color:#a0a5ae}button{background:#f2f3f5;color:#15171c}}";

fn document(title: &str, head_extra: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         {head_extra}<title>{title}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n{body}</body>\n</html>\n",
        title = escape_html(title),
    )
}

/// The error page: the error, the sample and settings, five lines of
/// source with the line at fault marked, and the skipped files. It
/// reloads itself every 2 seconds.
pub fn error_page(problem: &Problem) -> String {
    let mut body = String::from("<h1 class=\"error\">The theme cannot be shown</h1>\n");
    let _ = writeln!(
        body,
        "<p><code>{}</code></p>",
        escape_html(&problem.one_line())
    );
    if let Some(sample) = &problem.sample {
        let _ = writeln!(
            body,
            "<p>In sample <code>{}</code></p>",
            escape_html(sample)
        );
    }
    if let Some(settings) = &problem.settings {
        let _ = writeln!(
            body,
            "<p>Settings: <code>{}</code></p>",
            escape_html(settings)
        );
    }
    if !problem.excerpt.is_empty() {
        body.push_str("<pre>");
        for (n, text) in &problem.excerpt {
            let at = Some(*n) == problem.line;
            let _ = write!(
                body,
                "<span{}>{}{n:>5} | {}</span>",
                if at { " class=\"at\"" } else { "" },
                if at { "&gt;" } else { " " },
                escape_html(text),
            );
        }
        body.push_str("</pre>\n");
    }
    if !problem.skipped.is_empty() {
        let _ = writeln!(
            body,
            "<p class=\"muted\">Skipped: {}</p>",
            escape_html(&problem.skipped.join(", "))
        );
    }
    body.push_str(
        "<p class=\"muted\">Fix the file and save: this page reloads every 2 seconds. \
         <a href=\"/_kit\">Kit page</a></p>\n",
    );
    document(
        "Theme error",
        "<meta http-equiv=\"refresh\" content=\"2\">\n",
        &body,
    )
}

/// The kit page: every sample page, the settings and a form to change
/// them. `theme` is `Err` with the problem when the theme did not load;
/// `notice` is the reason a form was refused.
pub fn kit_page(
    theme: Result<&Theme, &Problem>,
    settings: &Settings,
    notice: Option<&str>,
) -> String {
    let mut body = String::new();
    match theme {
        Ok(theme) => {
            let _ = writeln!(
                body,
                "<h1>fpost-theme dev: {} {}</h1>",
                escape_html(theme.name()),
                escape_html(theme.version())
            );
        }
        Err(problem) => {
            body.push_str("<h1>fpost-theme dev</h1>\n");
            let _ = writeln!(
                body,
                "<p class=\"error\">The theme did not load: <code>{}</code></p>",
                escape_html(&problem.one_line())
            );
        }
    }
    if let Some(notice) = notice {
        let _ = writeln!(
            body,
            "<p class=\"error\" role=\"alert\">{}</p>",
            escape_html(notice)
        );
    }
    if let Ok(theme) = theme {
        body.push_str("<h2>Sample pages</h2>\n<ul>\n");
        for page in theme.sample_pages() {
            let _ = writeln!(
                body,
                "<li><a href=\"{}\">{}</a> <code class=\"muted\">{}</code></li>",
                escape_html(page.path),
                escape_html(page.label),
                escape_html(page.id),
            );
        }
        body.push_str("</ul>\n");
    }
    body.push_str("<h2>Settings</h2>\n<form method=\"get\" action=\"/_kit/set\">\n");
    let language = settings.language;
    let _ = writeln!(
        body,
        "<label for=\"lang\">Site language</label>\n<select id=\"lang\" name=\"lang\">{}{}</select>",
        option_tag("en", "English (en)", language == SiteLanguage::En),
        option_tag("vi", "Tiếng Việt (vi)", language == SiteLanguage::Vi),
    );
    let _ = writeln!(
        body,
        "<label for=\"branding\">Site logo, icon and cover</label>\n<select id=\"branding\" name=\"branding\">{}{}</select>",
        option_tag("on", "on", settings.branding),
        option_tag("off", "off", !settings.branding),
    );
    let _ = writeln!(
        body,
        "<label for=\"scheme\">Light or dark, as chosen by the reader</label>\n<select id=\"scheme\" name=\"scheme\">{}{}{}</select>",
        option_tag("auto", "not chosen", settings.scheme.is_none()),
        option_tag(
            "light",
            "light",
            settings.scheme == Some(ColorScheme::Light)
        ),
        option_tag("dark", "dark", settings.scheme == Some(ColorScheme::Dark)),
    );
    if let Ok(theme) = theme {
        let values = theme.resolve_options(&settings.options);
        for decl in theme.options() {
            let label = match language {
                SiteLanguage::En => &decl.label.en,
                SiteLanguage::Vi => &decl.label.vi,
            };
            let name = format!("opt.{}", decl.key);
            let id = escape_html(&name);
            let _ = writeln!(
                body,
                "<label for=\"{id}\">{} <code class=\"muted\">{}</code></label>",
                escape_html(label),
                escape_html(&decl.key),
            );
            let value = &values[&decl.key];
            let text = value.as_str().unwrap_or_default();
            let field = match &decl.kind {
                OptionKind::Color => format!(
                    "<input type=\"color\" id=\"{id}\" name=\"{id}\" value=\"{}\">",
                    escape_html(text)
                ),
                OptionKind::Text => format!(
                    "<input type=\"text\" id=\"{id}\" name=\"{id}\" maxlength=\"{}\" size=\"40\" value=\"{}\">",
                    fp_theme::MAX_TEXT_CHARS,
                    escape_html(text)
                ),
                OptionKind::Boolean => {
                    let on = value.as_bool().unwrap_or_default();
                    format!(
                        "<select id=\"{id}\" name=\"{id}\">{}{}</select>",
                        option_tag("true", "true", on),
                        option_tag("false", "false", !on),
                    )
                }
                OptionKind::Select(choices) => {
                    let mut select = format!("<select id=\"{id}\" name=\"{id}\">");
                    for choice in choices {
                        let label = match language {
                            SiteLanguage::En => &choice.label.en,
                            SiteLanguage::Vi => &choice.label.vi,
                        };
                        select.push_str(&option_tag(&choice.value, label, choice.value == text));
                    }
                    select.push_str("</select>");
                    select
                }
            };
            body.push_str(&field);
            body.push('\n');
        }
    }
    body.push_str("<div><button type=\"submit\">Apply</button></div>\n</form>\n");
    let _ = writeln!(
        body,
        "<p class=\"muted\">Now: {}</p>",
        escape_html(&settings.describe(theme.ok()))
    );
    body.push_str(
        "<p class=\"muted\">Settings live in memory only and survive reloads. \
         Pages show sample data; nothing is written.</p>\n",
    );
    document("fpost-theme dev", "", &body)
}

fn option_tag(value: &str, label: &str, selected: bool) -> String {
    format!(
        "<option value=\"{}\"{}>{}</option>",
        escape_html(value),
        if selected { " selected" } else { "" },
        escape_html(label)
    )
}

/// What the HTML post's frame shows: the real page lives on the blog, so
/// the preview shows a tall placeholder to judge the frame's layout.
pub fn frame_page() -> String {
    let body = "<div style=\"min-height:1200px;box-sizing:border-box;border:2px dashed #9a9ea6;\
                border-radius:8px;padding:24px;color:#15171c;background:repeating-linear-gradient(180deg,#f6f7f9 0 100px,#eceef1 100px 200px)\">\n\
                <h1>HTML post</h1>\n\
                <p>The post's own page appears here on the blog. This placeholder is about 1 200 px tall.</p>\n\
                </div>\n";
    document("HTML post", "", body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_covers_the_five_characters() {
        assert_eq!(
            escape_html(r#"<a href="x" title='y'>&</a>"#),
            "&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;&amp;&lt;/a&gt;"
        );
    }

    #[test]
    fn excerpt_is_five_lines_around_the_line() {
        let text = b"1\n2\n3\n4\n5\n6\n7\n";
        let lines: Vec<u32> = excerpt(text, 4).into_iter().map(|(n, _)| n).collect();
        assert_eq!(lines, [2, 3, 4, 5, 6]);
        let lines: Vec<u32> = excerpt(text, 1).into_iter().map(|(n, _)| n).collect();
        assert_eq!(lines, [1, 2, 3]);
        assert!(excerpt(b"\xff\xfe", 1).is_empty());
    }

    #[test]
    fn one_line_has_no_line_break() {
        let problem = Problem {
            location: location(Some("templates/a.html"), Some(3)),
            message: "bad\nthing".into(),
            sample: Some("front page, en".into()),
            settings: None,
            line: Some(3),
            excerpt: Vec::new(),
            skipped: Vec::new(),
        };
        assert_eq!(
            problem.one_line(),
            "error: templates/a.html:3: bad thing (in sample \"front page, en\")"
        );
    }

    #[test]
    fn the_error_page_escapes_and_marks_the_line() {
        let problem = Problem {
            location: "templates/a.html:2".into(),
            message: "<oops>".into(),
            sample: None,
            settings: None,
            line: Some(2),
            excerpt: vec![(1, "<p>".into()), (2, "<b>\"x\"</b>".into())],
            skipped: vec!["<x>".into()],
        };
        let page = error_page(&problem);
        assert!(page.contains("&lt;oops&gt;"));
        assert!(
            page.contains("<span class=\"at\">&gt;    2 | &lt;b&gt;&quot;x&quot;&lt;/b&gt;</span>")
        );
        assert!(page.contains("&lt;x&gt;"));
        assert!(!page.contains("<oops>") && !page.contains("<b>"));
        assert!(page.contains("<meta http-equiv=\"refresh\" content=\"2\">"));
    }
}
