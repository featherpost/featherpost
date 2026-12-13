//! Admin UI translations (English and Vietnamese) and language negotiation.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

/// A supported admin language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Locale {
    En,
    Vi,
}

impl Locale {
    /// BCP 47 code used in `lang` attributes and templates.
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Vi => "vi",
        }
    }

    /// Parse a code produced by [`Locale::code`].
    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "en" => Some(Self::En),
            "vi" => Some(Self::Vi),
            _ => None,
        }
    }
}

static CATALOGS: LazyLock<HashMap<Locale, HashMap<String, String>>> = LazyLock::new(|| {
    let parse = |text: &str| -> HashMap<String, String> {
        // Embedded at compile time; validity checked by `catalogs_parse_and_match`.
        toml::from_str(text).expect("embedded admin catalog is valid TOML")
    };
    HashMap::from([
        (
            Locale::En,
            parse(include_str!("../../templates/admin/locales/en.toml")),
        ),
        (
            Locale::Vi,
            parse(include_str!("../../templates/admin/locales/vi.toml")),
        ),
    ])
});

/// The translation of `key`, or `None` if the catalog lacks it.
pub fn translate(locale: Locale, key: &str) -> Option<&'static str> {
    CATALOGS.get(&locale)?.get(key).map(String::as_str)
}

/// A size in decimal units for the admin: GB with one decimal, MB and kB
/// whole, with the locale's decimal separator (`7,2 GB` in Vietnamese).
pub fn format_bytes(locale: Locale, bytes: u64) -> String {
    const KB: u64 = 1_000;
    const MB: u64 = 1_000_000;
    const GB: u64 = 1_000_000_000;
    let text = if bytes >= GB {
        // Tenths of a GB, rounded half up, in integers.
        let tenths = (bytes + GB / 20) / (GB / 10);
        format!("{}.{} GB", tenths / 10, tenths % 10)
    } else if bytes >= MB {
        format!("{} MB", (bytes + MB / 2) / MB)
    } else if bytes >= KB {
        format!("{} kB", (bytes + KB / 2) / KB)
    } else {
        format!("{bytes} B")
    };
    match locale {
        Locale::Vi => text.replace('.', ","),
        Locale::En => text,
    }
}

/// A count with the locale's thousands separator: `3.204` (Vietnamese) or
/// `3,204`.
pub fn group_digits(locale: Locale, n: u64) -> String {
    let sep = match locale {
        Locale::Vi => '.',
        Locale::En => ',',
    };
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(d);
    }
    out
}

/// `used / total` in one unit for the dashboard tile (`32,8 / 40 GB`): GB
/// with one decimal, a trailing `.0` dropped, else whole MB. Under 1 GB of
/// a GB total, `used` keeps its own unit (`21 MB / 4,1 GB`), never `0`.
pub fn format_bytes_pair(locale: Locale, used: u64, total: u64) -> String {
    const MB: u64 = 1_000_000;
    const GB: u64 = 1_000_000_000;
    if total >= GB && used < GB {
        let total = format_bytes_pair(locale, total, total);
        let total = total.rsplit_once(" / ").map_or(total.as_str(), |(_, t)| t);
        return format!("{} / {total}", format_bytes(locale, used));
    }
    let text = if total >= GB {
        let tenths = |b: u64| (b + GB / 20) / (GB / 10);
        let num = |t: u64| {
            if t.is_multiple_of(10) {
                (t / 10).to_string()
            } else {
                format!("{}.{}", t / 10, t % 10)
            }
        };
        format!("{} / {} GB", num(tenths(used)), num(tenths(total)))
    } else {
        let mb = |b: u64| (b + MB / 2) / MB;
        format!("{} / {} MB", mb(used), mb(total))
    };
    match locale {
        Locale::Vi => text.replace('.', ","),
        Locale::En => text,
    }
}

/// Fill each `{name}` in `template` with `value(name)`, in one pass: a
/// filled value is never scanned again, so a value holding `{x}` stays as
/// it is. A placeholder `value` does not know is left untouched.
pub fn fill(template: &str, value: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let filled = (name_len > 0 && after[name_len..].starts_with('}'))
            .then(|| value(&after[..name_len]))
            .flatten();
        match filled {
            Some(text) => {
                out.push_str(&text);
                rest = &after[name_len + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Every entry whose key starts with `prefix` (e.g. `editor.`), sorted by key,
/// for strings handed to the admin JavaScript.
pub fn with_prefix(locale: Locale, prefix: &str) -> BTreeMap<&'static str, &'static str> {
    CATALOGS
        .get(&locale)
        .map(|catalog| {
            catalog
                .iter()
                .filter(|(key, _)| key.starts_with(prefix))
                .map(|(key, text)| (key.as_str(), text.as_str()))
                .collect()
        })
        .unwrap_or_default()
}

/// Pick the admin language from an `Accept-Language` header; English by default.
pub fn negotiate(accept_language: Option<&str>) -> Locale {
    negotiate_supported(accept_language).unwrap_or(Locale::En)
}

/// The admin language `Accept-Language` asks for, if it names one the
/// admin speaks.
pub fn negotiate_supported(accept_language: Option<&str>) -> Option<Locale> {
    let mut best: Option<(Locale, f32)> = None;
    for entry in accept_language.unwrap_or_default().split(',') {
        let mut parts = entry.split(';');
        let tag = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
        // Keep only the letters of the primary subtag, so a stray byte
        // ("vi\u{fffd}") does not hide the language.
        let primary: String = tag
            .split('-')
            .next()
            .unwrap_or_default()
            .chars()
            .filter(char::is_ascii_alphabetic)
            .collect();
        let Some(locale) = Locale::from_code(&primary) else {
            continue;
        };
        let mut q = Some(1.0_f32);
        for param in parts {
            let Some((name, value)) = param.split_once('=') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("q") {
                q = value.trim().parse::<f32>().ok().filter(|q| q.is_finite());
            }
        }
        let Some(q) = q.filter(|q| *q > 0.0) else {
            continue;
        };
        if best.is_none_or(|(_, best_q)| q > best_q) {
            best = Some((locale, q));
        }
    }
    best.map(|(locale, _)| locale)
}

#[cfg(test)]
mod tests {
    #[test]
    fn pair_shares_a_unit() {
        assert_eq!(
            super::format_bytes_pair(Locale::Vi, 32_800_000_000, 40_000_000_000),
            "32,8 / 40 GB"
        );
        assert_eq!(
            super::format_bytes_pair(Locale::En, 32_800_000_000, 40_000_000_000),
            "32.8 / 40 GB"
        );
        assert_eq!(
            super::format_bytes_pair(Locale::En, 300_000_000, 500_000_000),
            "300 / 500 MB"
        );
    }

    #[test]
    fn pair_never_rounds_a_small_use_to_zero() {
        // Under 1 GB of a GB total: the use keeps its own unit.
        assert_eq!(
            super::format_bytes_pair(Locale::Vi, 21_000_000, 4_100_000_000),
            "21 MB / 4,1 GB"
        );
        assert_eq!(
            super::format_bytes_pair(Locale::En, 900_000_000, 4_100_000_000),
            "900 MB / 4.1 GB"
        );
        assert_eq!(
            super::format_bytes_pair(Locale::En, 1_000_000_000, 4_100_000_000),
            "1 / 4.1 GB"
        );
    }

    #[test]
    fn group_digits_uses_the_locale_separator() {
        assert_eq!(super::group_digits(Locale::Vi, 0), "0");
        assert_eq!(super::group_digits(Locale::Vi, 999), "999");
        assert_eq!(super::group_digits(Locale::Vi, 3204), "3.204");
        assert_eq!(super::group_digits(Locale::Vi, 1_000_000), "1.000.000");
        assert_eq!(super::group_digits(Locale::En, 1_234_567), "1,234,567");
        assert_eq!(super::group_digits(Locale::En, 1000), "1,000");
    }

    #[test]
    fn format_bytes_uses_decimal_units_and_the_locale_separator() {
        assert_eq!(super::format_bytes(Locale::Vi, 7_200_000_000), "7,2 GB");
        assert_eq!(super::format_bytes(Locale::En, 7_200_000_000), "7.2 GB");
        assert_eq!(super::format_bytes(Locale::En, 999_600_000), "1000 MB");
        assert_eq!(super::format_bytes(Locale::En, 3_400_000), "3 MB");
        assert_eq!(super::format_bytes(Locale::En, 1_500), "2 kB");
        assert_eq!(super::format_bytes(Locale::En, 12), "12 B");
    }

    use super::*;
    use std::collections::BTreeSet;

    fn keys(locale: Locale) -> BTreeSet<String> {
        CATALOGS[&locale].keys().cloned().collect()
    }

    #[test]
    fn fill_is_one_pass() {
        let value = |name: &str| match name {
            "a" => Some("{b}".to_string()),
            "b" => Some("B".to_string()),
            _ => None,
        };
        assert_eq!(fill("x {a} y {b} {c} {} {", value), "x {b} y B {c} {} {");
        assert_eq!(fill("", value), "");
        assert_eq!(fill("ổ {b}đĩa", value), "ổ Bđĩa");
    }

    #[test]
    fn catalogs_parse_and_match() {
        let en = keys(Locale::En);
        let vi = keys(Locale::Vi);
        assert!(!en.is_empty());
        assert_eq!(en, vi, "en.toml and vi.toml must have the same keys");
    }

    #[test]
    fn translates_vietnamese() {
        assert_eq!(translate(Locale::Vi, "nav.dashboard"), Some("Tổng quan"));
        assert_eq!(translate(Locale::En, "nav.dashboard"), Some("Overview"));
        assert_eq!(translate(Locale::En, "missing.key"), None);
    }

    #[test]
    fn with_prefix_filters_keys() {
        let nav = with_prefix(Locale::En, "nav.");
        assert_eq!(nav.get("nav.dashboard"), Some(&"Overview"));
        assert!(nav.keys().all(|k| k.starts_with("nav.")));
        assert!(with_prefix(Locale::Vi, "no-such-prefix.").is_empty());
    }

    #[test]
    fn locale_codes_round_trip() {
        for l in [Locale::En, Locale::Vi] {
            assert_eq!(Locale::from_code(l.code()), Some(l));
        }
        assert_eq!(Locale::from_code("fr"), None);
    }

    #[test]
    fn negotiation() {
        assert_eq!(negotiate(None), Locale::En);
        assert_eq!(negotiate(Some("")), Locale::En);
        assert_eq!(negotiate(Some("vi")), Locale::Vi);
        assert_eq!(negotiate(Some("vi-VN,vi;q=0.9,en;q=0.8")), Locale::Vi);
        assert_eq!(negotiate(Some("fr-FR,vi;q=0.5")), Locale::Vi);
        assert_eq!(negotiate(Some("vi-VN;q=0.8, en;q=0.9")), Locale::En);
        assert_eq!(negotiate(Some("VI")), Locale::Vi);
        assert_eq!(negotiate(Some("*")), Locale::En);
        assert_eq!(negotiate(Some("fr")), Locale::En);
        assert_eq!(negotiate(Some(";;q=abc,vi;q=0")), Locale::En);
        assert_eq!(negotiate(Some("en;q=abc, vi;q=0.3")), Locale::Vi);
        assert_eq!(negotiate(Some("vi;Q=0.1, en;q=0.5")), Locale::En);
        assert_eq!(negotiate(Some("vi\u{fffd}")), Locale::Vi);
    }
}
