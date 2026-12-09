//! A small XML writer for the feed and the sitemap: text is always escaped,
//! characters XML 1.0 forbids are dropped.

/// Characters XML 1.0 does not allow: C0 controls except tab, LF and CR,
/// and U+FFFE / U+FFFF.
fn forbidden(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{8}' | '\u{B}' | '\u{C}' | '\u{E}'..='\u{1F}' | '\u{FFFE}' | '\u{FFFF}')
}

/// Escape `text` for element content.
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().filter(|c| !forbidden(*c)) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

/// Escape `text` for a double-quoted attribute value.
pub fn escape_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().filter(|c| !forbidden(*c)) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

/// `text` as a CDATA section; every `]]>` is split over two sections.
pub fn cdata(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !forbidden(*c)).collect();
    format!("<![CDATA[{}]]>", clean.replace("]]>", "]]]]><![CDATA[>"))
}

/// Builds a document element by element.
#[derive(Default)]
pub struct Writer {
    out: String,
}

impl Writer {
    /// A document that starts with the XML declaration.
    pub fn new() -> Self {
        Self {
            out: "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n".to_string(),
        }
    }

    /// `<name attr="value">` (attribute values are escaped).
    pub fn open(&mut self, name: &str, attrs: &[(&str, &str)]) {
        self.out
            .push_str(&format!("<{name}{}>\n", attributes(attrs)));
    }

    pub fn close(&mut self, name: &str) {
        self.out.push_str(&format!("</{name}>\n"));
    }

    /// `<name>text</name>` with the text escaped.
    pub fn text(&mut self, name: &str, text: &str) {
        self.text_with(name, &[], text);
    }

    /// Like [`Writer::text`], with attributes.
    pub fn text_with(&mut self, name: &str, attrs: &[(&str, &str)], text: &str) {
        self.out.push_str(&format!(
            "<{name}{}>{}</{name}>\n",
            attributes(attrs),
            escape_text(text)
        ));
    }

    /// `<name>` holding a CDATA section.
    pub fn cdata(&mut self, name: &str, text: &str) {
        self.out
            .push_str(&format!("<{name}>{}</{name}>\n", cdata(text)));
    }

    /// `<name attr="value"/>`.
    pub fn empty(&mut self, name: &str, attrs: &[(&str, &str)]) {
        self.out
            .push_str(&format!("<{name}{}/>\n", attributes(attrs)));
    }

    pub fn finish(self) -> String {
        self.out
    }
}

fn attributes(attrs: &[(&str, &str)]) -> String {
    attrs
        .iter()
        .map(|(key, value)| format!(" {key}=\"{}\"", escape_attr(value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escape_text_and_attr() {
        assert_eq!(escape_text("a & <b> \"c\""), "a &amp; &lt;b&gt; \"c\"");
        assert_eq!(escape_attr("a\"b'<&>"), "a&quot;b&apos;&lt;&amp;&gt;");
    }

    #[test]
    fn xml_strips_control_chars() {
        let dirty = "a\u{0}\u{1}\u{8}\u{B}\u{C}\u{E}\u{1F}\u{FFFE}\u{FFFF}b\tc\nd\re";
        assert_eq!(escape_text(dirty), "ab\tc\nd\re");
        assert_eq!(escape_attr(dirty), "ab&#9;c&#10;d&#13;e");
        assert_eq!(cdata(dirty), "<![CDATA[ab\tc\nd\re]]>");
    }

    #[test]
    fn writer_escapes_attributes_in_every_element_form() {
        let mut xml = Writer::new();
        xml.open("a", &[("k", "v\"<")]);
        xml.empty("b", &[("k", "v\"<")]);
        xml.text_with("c", &[("k", "v\"<")], "t");
        let out = xml.finish();
        for line in [
            "<a k=\"v&quot;&lt;\">",
            "<b k=\"v&quot;&lt;\"/>",
            "<c k=\"v&quot;&lt;\">t</c>",
        ] {
            assert!(out.contains(line), "{line}: {out}");
        }
    }

    #[test]
    fn cdata_splits_terminator() {
        assert_eq!(cdata("x]]>y"), "<![CDATA[x]]]]><![CDATA[>y]]>");
    }
}
