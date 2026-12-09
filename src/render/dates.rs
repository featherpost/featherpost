//! Date formatting for the public blog.

use jiff::Timestamp;
use jiff::tz::TimeZone;

/// The language the public blog is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteLanguage {
    En,
    Vi,
}

impl SiteLanguage {
    /// `en` or `vi`.
    pub fn code(self) -> &'static str {
        match self {
            SiteLanguage::En => "en",
            SiteLanguage::Vi => "vi",
        }
    }

    /// The language for a stored code.
    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "en" => Some(SiteLanguage::En),
            "vi" => Some(SiteLanguage::Vi),
            _ => None,
        }
    }
}

const MONTHS_EN: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A stored UTC timestamp as a date in the site's time zone:
/// `2 tháng 12, 2026` or `December 2, 2026`. Unparseable input is returned unchanged.
pub fn public_date(ts: &str, tz: &TimeZone, lang: SiteLanguage) -> String {
    let Ok(stamp) = ts.parse::<Timestamp>() else {
        return ts.to_string();
    };
    let date = tz.to_datetime(stamp).date();
    let (year, month, day) = (date.year(), date.month(), date.day());
    match lang {
        SiteLanguage::Vi => format!("{day} tháng {month}, {year}"),
        SiteLanguage::En => format!("{} {day}, {year}", MONTHS_EN[month as usize - 1]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_date_uses_site_zone() {
        let hcm = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        assert_eq!(
            public_date("2026-12-01T23:30:00Z", &hcm, SiteLanguage::Vi),
            "2 tháng 12, 2026"
        );
        assert_eq!(
            public_date("2026-12-01T23:30:00Z", &TimeZone::UTC, SiteLanguage::En),
            "December 1, 2026"
        );
    }

    #[test]
    fn unparseable_input_is_unchanged() {
        assert_eq!(
            public_date("not a date", &TimeZone::UTC, SiteLanguage::En),
            "not a date"
        );
    }
}
