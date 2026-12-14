//! The blog's font choice and the stylesheet and head links built from it.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use super::catalog::{CATALOG, Family, Subset, catalog_version};
use crate::render::fnv1a64;

/// Body text size: the blog's `--font-scale`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Scale {
    Small,
    #[default]
    Normal,
    Large,
}

impl Scale {
    /// The `--font-scale` value; `None` for the theme's own size.
    pub fn value(self) -> Option<&'static str> {
        match self {
            Scale::Small => Some("0.9375"),
            Scale::Normal => None,
            Scale::Large => Some("1.125"),
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Scale::Small => "small",
            Scale::Normal => "normal",
            Scale::Large => "large",
        }
    }

    pub fn from_code(code: &str) -> Option<Scale> {
        match code {
            "small" => Some(Scale::Small),
            "normal" => Some(Scale::Normal),
            "large" => Some(Scale::Large),
            _ => None,
        }
    }
}

/// The blog's font choice; `None` means the theme's own font.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct FontChoice {
    pub heading: Option<&'static Family>,
    pub body: Option<&'static Family>,
    pub scale: Scale,
}

impl FontChoice {
    /// 16 lowercase hex digits of the generated stylesheet, so any change to
    /// the catalog, the stacks or the CSS format changes the `?v=` too.
    /// Memoised per choice because pages ask for it on every request.
    pub fn hash(&self) -> String {
        static CACHE: LazyLock<Mutex<HashMap<String, String>>> =
            LazyLock::new(|| Mutex::new(HashMap::new()));
        let key = format!(
            "{}\0{}\0{}",
            self.heading.map_or("", |f| f.name),
            self.body.map_or("", |f| f.name),
            self.scale.code()
        );
        if let Some(hit) = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
        {
            return hit.clone();
        }
        let hash = format!("{:016x}", fnv1a64(stylesheet(self).as_bytes()));
        CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, hash.clone());
        hash
    }

    pub fn stylesheet_url(&self) -> String {
        format!("/fonts/fonts.css?v={}", self.hash())
    }
}

/// The blog's font stylesheet: every `@font-face`, a class per family and,
/// when the choice sets anything, one `:root` rule with the variables.
pub fn stylesheet(choice: &FontChoice) -> String {
    let version = format!("{:016x}", catalog_version());
    let mut css = String::new();
    for family in CATALOG {
        for face in family.faces {
            css.push_str(&format!(
                "@font-face{{font-family:\"{}\";font-style:{};font-weight:{};font-display:swap;src:url(\"/fonts/{}?v={}\") format(\"woff2\");unicode-range:{}}}\n",
                family.name,
                if face.italic { "italic" } else { "normal" },
                face.weight,
                face.file,
                version,
                face.subset.unicode_range(),
            ));
        }
    }
    for family in CATALOG {
        css.push_str(&format!(
            ".{}{{font-family:\"{}\", {}}}\n",
            family.class, family.name, family.stack
        ));
    }
    let mut vars = String::new();
    if let Some(f) = choice.heading {
        vars.push_str(&format!("--font-heading:\"{}\", {};", f.name, f.stack));
    }
    if let Some(f) = choice.body {
        vars.push_str(&format!("--font-body:\"{}\", {};", f.name, f.stack));
    }
    if let Some(v) = choice.scale.value() {
        vars.push_str(&format!("--font-scale:{v};"));
    }
    if !vars.is_empty() {
        css.push_str(&format!(":root{{{}}}\n", vars.trim_end_matches(';')));
    }
    css
}

/// The links every themed page gets: preloads of the body font's regular
/// face (the subsets the blog's language needs), then the stylesheet.
pub fn head_links(choice: &FontChoice, language: fp_theme::SiteLanguage) -> String {
    let version = format!("{:016x}", catalog_version());
    let subsets: &[Subset] = match language {
        fp_theme::SiteLanguage::Vi => &[Subset::Vietnamese, Subset::Latin],
        _ => &[Subset::Latin],
    };
    let mut links = String::new();
    if let Some(family) = choice.body {
        for subset in subsets {
            let face = family
                .faces
                .iter()
                .find(|f| f.weight == 400 && !f.italic && f.subset == *subset);
            if let Some(face) = face {
                links.push_str(&format!(
                    "<link rel=\"preload\" href=\"/fonts/{}?v={version}\" as=\"font\" type=\"font/woff2\" crossorigin>\n",
                    face.file
                ));
            }
        }
    }
    links.push_str(&format!(
        "<link rel=\"stylesheet\" href=\"{}\">\n",
        choice.stylesheet_url()
    ));
    links
}

/// Insert `links` before the first `</head>` (ASCII case-insensitive) that
/// is not inside an HTML comment. Without one the page is returned as is.
pub fn inject_head(html: &str, links: &str) -> String {
    match fp_theme::head::find_head_end(html) {
        Some(i) => {
            let mut out = String::with_capacity(html.len() + links.len());
            out.push_str(&html[..i]);
            out.push_str(links);
            out.push_str(&html[i..]);
            out
        }
        None => html.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::fonts::family;

    fn chosen(heading: &str, body: &str, scale: Scale) -> FontChoice {
        FontChoice {
            heading: family(heading),
            body: family(body),
            scale,
        }
    }

    #[test]
    fn default_stylesheet_has_every_face_and_no_root() {
        let css = stylesheet(&FontChoice::default());
        let total: usize = CATALOG.iter().map(|f| f.faces.len()).sum();
        assert_eq!(css.matches("@font-face{").count(), total);
        assert_eq!(css.matches("font-display:swap").count(), total);
        assert_eq!(css.matches("unicode-range:").count(), total);
        assert_eq!(css.matches("format(\"woff2\")").count(), total);
        assert!(css.contains("src:url(\"/fonts/lora-latin-400-normal.woff2?v="));
        for f in CATALOG {
            assert!(
                css.contains(&format!(".{}{{font-family:", f.class)),
                "{}",
                f.class
            );
        }
        assert!(!css.contains(":root"));
    }

    #[test]
    fn chosen_fonts_set_the_root_variables() {
        let css = stylesheet(&chosen("Playfair Display", "Lora", Scale::Large));
        let stack = family("Lora").unwrap().stack;
        let expected = format!(
            ":root{{--font-heading:\"Playfair Display\", {stack};--font-body:\"Lora\", {stack};--font-scale:1.125}}"
        );
        assert!(css.contains(&expected), "{css}");
    }

    #[test]
    fn hash_is_stable_and_follows_the_choice() {
        let a = chosen("Playfair Display", "Lora", Scale::Large);
        assert_eq!(a.hash(), a.hash());
        assert_eq!(a.hash().len(), 16);
        assert_ne!(a.hash(), FontChoice::default().hash());
        assert!(a.stylesheet_url().starts_with("/fonts/fonts.css?v="));
    }

    #[test]
    fn hash_is_the_hash_of_the_served_stylesheet() {
        for choice in [
            FontChoice::default(),
            chosen("Playfair Display", "Lora", Scale::Large),
        ] {
            assert_eq!(
                choice.hash(),
                format!("{:016x}", fnv1a64(stylesheet(&choice).as_bytes()))
            );
        }
    }
}
