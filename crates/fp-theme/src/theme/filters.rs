//! The template filters `date` and `iso`, and the site values they and
//! `t()` read from the render context (`site.language`,
//! `site.timezone_name`).

use jiff::Timestamp;
use jiff::tz::TimeZone;
use minijinja::{Error, ErrorKind, State, Value};

use crate::dates::{SiteLanguage, public_date};

/// `site.<field>` of the render context as a string.
fn site_field(state: &State, field: &str) -> Result<String, Error> {
    state
        .lookup("site")
        .and_then(|site| site.get_attr(field).ok())
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("the render context needs site.{field}"),
            )
        })
}

pub(super) fn site_language(state: &State) -> Result<SiteLanguage, Error> {
    let code = site_field(state, "language")?;
    SiteLanguage::from_code(&code).ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("unknown site language {code:?}"),
        )
    })
}

/// `ts|date`: a stored UTC timestamp as a date in the site zone and language.
/// Unparseable input is returned unchanged and logged once per render.
pub(super) fn date_filter(state: &mut State, ts: &str) -> Result<String, Error> {
    let lang = site_language(state)?;
    let zone = site_field(state, "timezone_name")?;
    let tz = TimeZone::get(&zone).map_err(|_| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("unknown time zone {zone:?}"),
        )
    })?;
    if ts.parse::<Timestamp>().is_err() {
        warn_bad_timestamp(state, ts);
    }
    Ok(public_date(ts, &tz, lang))
}

/// `ts|iso`: RFC 3339 in UTC, for `<time datetime>`. Unparseable input is
/// returned unchanged and logged once per render, like `date`: one bad
/// stored timestamp must not turn every page that lists the post into an
/// error.
pub(super) fn iso_filter(state: &mut State, ts: &str) -> String {
    match ts.parse::<Timestamp>() {
        Ok(stamp) => stamp.to_string(),
        Err(_) => {
            warn_bad_timestamp(state, ts);
            ts.to_string()
        }
    }
}

/// Log an unparseable timestamp the first time a render meets one.
fn warn_bad_timestamp(state: &mut State, ts: &str) {
    if state.get_temp("bad_timestamp_logged").is_none() {
        state.set_temp("bad_timestamp_logged", Value::from(true));
        tracing::warn!(value = ts, "unparseable timestamp passed through unchanged");
    }
}
