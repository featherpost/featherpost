//! The app font catalog: ten families, embedded in the binary.
//!
//! The files come from Fontsource (see `scripts/fetch-fonts.sh`); every
//! family ships `latin`, `latin-ext` and `vietnamese` subsets. Later
//! layers build the stylesheet and serve `/fonts/*` from this catalog.

use std::sync::OnceLock;

use super::{fnv1a64, fnv1a64_extend};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Serif,
    Sans,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subset {
    Latin,
    LatinExt,
    Vietnamese,
}

impl Subset {
    pub const ALL: [Subset; 3] = [Subset::Latin, Subset::LatinExt, Subset::Vietnamese];

    /// Fontsource's `unicode-range` for the subset.
    pub fn unicode_range(self) -> &'static str {
        match self {
            Subset::Latin => {
                "U+0000-00FF,U+0131,U+0152-0153,U+02BB-02BC,U+02C6,U+02DA,U+02DC,U+0304,U+0308,U+0329,U+2000-206F,U+20AC,U+2122,U+2191,U+2193,U+2212,U+2215,U+FEFF,U+FFFD"
            }
            Subset::LatinExt => {
                "U+0100-02BA,U+02BD-02C5,U+02C7-02CC,U+02CE-02D7,U+02DD-02FF,U+0304,U+0308,U+0329,U+1D00-1DBF,U+1E00-1E9F,U+1EF2-1EFF,U+2020,U+20A0-20AB,U+20AD-20C0,U+2113,U+2C60-2C7F,U+A720-A7FF"
            }
            Subset::Vietnamese => {
                "U+0102-0103,U+0110-0111,U+0128-0129,U+0168-0169,U+01A0-01A1,U+01AF-01B0,U+0300-0301,U+0303-0304,U+0308-0309,U+0323,U+0329,U+1EA0-1EF9,U+20AB"
            }
        }
    }

    /// The subset's name in Fontsource file names.
    pub fn id(self) -> &'static str {
        match self {
            Subset::Latin => "latin",
            Subset::LatinExt => "latin-ext",
            Subset::Vietnamese => "vietnamese",
        }
    }
}

/// One woff2 file: a weight and style in one subset.
#[derive(Debug)]
pub struct Face {
    pub weight: u16,
    pub italic: bool,
    pub subset: Subset,
    /// Fontsource's file name, served at `/fonts/<file>`.
    pub file: &'static str,
    pub bytes: &'static [u8],
}

#[derive(Debug)]
pub struct Family {
    /// Name as stored in documents and settings, and used in CSS.
    pub name: &'static str,
    /// Fontsource id: the directory and file-name prefix.
    pub id: &'static str,
    /// CSS class for `fontFamily` spans in posts.
    pub class: &'static str,
    pub category: Category,
    /// Fallback fonts that follow the family name in `font-family`.
    pub stack: &'static str,
    pub faces: &'static [Face],
    /// The SIL Open Font License text shipped with the family.
    pub license: &'static str,
}

const SERIF: &str = r#"Georgia, "Times New Roman", serif"#;
const SANS: &str = r#"system-ui, -apple-system, "Segoe UI", Roboto, sans-serif"#;

macro_rules! style {
    (normal) => {
        false
    };
    (italic) => {
        true
    };
}

macro_rules! face {
    ($id:literal, $subset:ident, $sub:literal, $weight:literal, $style:ident) => {
        Face {
            weight: $weight,
            italic: style!($style),
            subset: Subset::$subset,
            file: concat!(
                $id,
                "-",
                $sub,
                "-",
                $weight,
                "-",
                stringify!($style),
                ".woff2"
            ),
            bytes: include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/fonts/",
                $id,
                "/",
                $id,
                "-",
                $sub,
                "-",
                $weight,
                "-",
                stringify!($style),
                ".woff2"
            )),
        }
    };
}

/// Every listed weight and style in all three subsets.
macro_rules! faces {
    ($id:literal: $(($weight:literal, $style:ident)),+ $(,)?) => {
        &[$(
            face!($id, Latin, "latin", $weight, $style),
            face!($id, LatinExt, "latin-ext", $weight, $style),
            face!($id, Vietnamese, "vietnamese", $weight, $style),
        )+]
    };
}

macro_rules! family {
    ($name:literal, $id:literal, $class:literal, $category:ident, $stack:ident,
     [$(($weight:literal, $style:ident)),+ $(,)?]) => {
        Family {
            name: $name,
            id: $id,
            class: $class,
            category: Category::$category,
            stack: $stack,
            faces: faces!($id: $(($weight, $style)),+),
            license: include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/fonts/",
                $id,
                "/OFL.txt"
            )),
        }
    };
}

/// The families in the order the pickers list them.
pub static CATALOG: &[Family] = &[
    family!(
        "Literata",
        "literata",
        "font-literata",
        Serif,
        SERIF,
        [(400, normal), (400, italic), (600, normal), (700, normal)]
    ),
    family!(
        "Be Vietnam Pro",
        "be-vietnam-pro",
        "font-be-vietnam-pro",
        Sans,
        SANS,
        [(400, normal), (500, normal), (600, normal), (700, normal)]
    ),
    family!(
        "Lora",
        "lora",
        "font-lora",
        Serif,
        SERIF,
        [(400, normal), (400, italic), (700, normal)]
    ),
    family!(
        "Noto Serif",
        "noto-serif",
        "font-noto-serif",
        Serif,
        SERIF,
        [(400, normal), (400, italic), (700, normal)]
    ),
    family!(
        "Inter",
        "inter",
        "font-inter",
        Sans,
        SANS,
        [(400, normal), (400, italic), (700, normal)]
    ),
    family!(
        "Source Serif 4",
        "source-serif-4",
        "font-source-serif-4",
        Serif,
        SERIF,
        [(400, normal), (400, italic), (700, normal)]
    ),
    family!(
        "Merriweather",
        "merriweather",
        "font-merriweather",
        Serif,
        SERIF,
        [(400, normal), (400, italic), (700, normal)]
    ),
    family!(
        "Playfair Display",
        "playfair-display",
        "font-playfair-display",
        Serif,
        SERIF,
        [(400, normal), (700, normal)]
    ),
    family!(
        "Montserrat",
        "montserrat",
        "font-montserrat",
        Sans,
        SANS,
        [(400, normal), (400, italic), (700, normal)]
    ),
    family!(
        "Nunito",
        "nunito",
        "font-nunito",
        Sans,
        SANS,
        [(400, normal), (400, italic), (700, normal)]
    ),
];

/// The family called `name` (exact match), if the catalog has it.
pub fn family(name: &str) -> Option<&'static Family> {
    CATALOG.iter().find(|f| f.name == name)
}

/// The face stored in the file `name` (a Fontsource file name).
pub fn file(name: &str) -> Option<&'static Face> {
    CATALOG
        .iter()
        .flat_map(|f| f.faces)
        .find(|face| face.file == name)
}

/// The licence text of the family with Fontsource id `id`.
pub fn license(id: &str) -> Option<&'static str> {
    CATALOG.iter().find(|f| f.id == id).map(|f| f.license)
}

/// FNV-1a 64 over every font file, in catalog order. Computed once.
pub fn catalog_version() -> u64 {
    static VERSION: OnceLock<u64> = OnceLock::new();
    *VERSION.get_or_init(|| {
        CATALOG
            .iter()
            .flat_map(|f| f.faces)
            .fold(0xcbf2_9ce4_8422_2325, |hash, face| {
                fnv1a64_extend(hash, face.bytes)
            })
    })
}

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

impl PartialEq for Family {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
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
        if let Some(hit) = CACHE.lock().unwrap().get(&key) {
            return hit.clone();
        }
        let hash = format!("{:016x}", fnv1a64(stylesheet(self).as_bytes()));
        CACHE.lock().unwrap().insert(key, hash.clone());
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
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            match html[i + 4..].find("-->") {
                Some(end) => i += 4 + end + 3,
                None => break,
            }
        } else if bytes[i..].len() >= 7 && bytes[i..i + 7].eq_ignore_ascii_case(b"</head>") {
            let mut out = String::with_capacity(html.len() + links.len());
            out.push_str(&html[..i]);
            out.push_str(links);
            out.push_str(&html[i..]);
            return out;
        } else {
            i += 1;
        }
    }
    html.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const NAMES: [&str; 10] = [
        "Literata",
        "Be Vietnam Pro",
        "Lora",
        "Noto Serif",
        "Inter",
        "Source Serif 4",
        "Merriweather",
        "Playfair Display",
        "Montserrat",
        "Nunito",
    ];

    #[test]
    fn ten_families_in_order() {
        let names: Vec<&str> = CATALOG.iter().map(|f| f.name).collect();
        assert_eq!(names, NAMES);
    }

    #[test]
    fn classes_follow_the_name_and_are_unique() {
        let mut seen = HashSet::new();
        for f in CATALOG {
            let expected = format!("font-{}", f.name.to_lowercase().replace(' ', "-"));
            assert_eq!(f.class, expected);
            assert!(seen.insert(f.class), "{}", f.class);
        }
    }

    #[test]
    fn every_family_has_its_faces_in_all_subsets() {
        let faces = |name: &str| -> Vec<(u16, bool)> {
            let mut list: Vec<(u16, bool)> = family(name)
                .unwrap()
                .faces
                .iter()
                .filter(|f| f.subset == Subset::Latin)
                .map(|f| (f.weight, f.italic))
                .collect();
            list.sort();
            list
        };
        assert_eq!(
            faces("Literata"),
            [(400, false), (400, true), (600, false), (700, false)]
        );
        assert_eq!(
            faces("Be Vietnam Pro"),
            [(400, false), (500, false), (600, false), (700, false)]
        );
        assert_eq!(faces("Playfair Display"), [(400, false), (700, false)]);
        for name in NAMES {
            let f = family(name).unwrap();
            if !["Literata", "Be Vietnam Pro", "Playfair Display"].contains(&name) {
                assert_eq!(
                    faces(name),
                    [(400, false), (400, true), (700, false)],
                    "{name}"
                );
            }
            for face in f.faces.iter().filter(|x| x.subset == Subset::Latin) {
                for subset in Subset::ALL {
                    let n = f
                        .faces
                        .iter()
                        .filter(|x| {
                            x.subset == subset && x.weight == face.weight && x.italic == face.italic
                        })
                        .count();
                    assert_eq!(n, 1, "{name} {} {subset:?}", face.weight);
                }
            }
            assert_eq!(f.faces.len() % 3, 0);
        }
    }

    #[test]
    fn files_are_woff2_named_like_fontsource() {
        for f in CATALOG {
            for face in f.faces {
                assert!(face.bytes.starts_with(b"wOF2"), "{}", face.file);
                let style = if face.italic { "italic" } else { "normal" };
                assert_eq!(
                    face.file,
                    format!(
                        "{}-{}-{}-{style}.woff2",
                        f.id,
                        face.subset.id(),
                        face.weight
                    )
                );
            }
        }
    }

    #[test]
    fn licenses_are_the_ofl() {
        for f in CATALOG {
            assert!(f.license.contains("SIL Open Font License"), "{}", f.name);
            assert_eq!(license(f.id), Some(f.license));
        }
        assert_eq!(license("comic-sans"), None);
    }

    #[test]
    fn lookups() {
        assert_eq!(family("Lora").unwrap().class, "font-lora");
        assert!(family("Comic Sans").is_none());
        assert!(file("lora-vietnamese-400-normal.woff2").is_some());
        assert!(file("lora-vietnamese-500-normal.woff2").is_none());
    }

    #[test]
    fn version_is_stable_and_nonzero() {
        assert_ne!(catalog_version(), 0);
        assert_eq!(catalog_version(), catalog_version());
    }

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
