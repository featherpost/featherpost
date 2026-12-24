//! Blog › Blog info: the form with the blog's name, description, language
//! and time zone. The section is drawn by `blog.rs`.

use std::collections::BTreeMap;

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::{Value, context};
use serde::Deserialize;

use super::blog::{Messages, Section, render};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

#[derive(Deserialize)]
pub(super) struct SiteForm {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

/// The values typed in a refused form.
pub(super) struct SiteValues {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

pub(super) async fn save_site(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<SiteForm>,
) -> Result<Response, AppError> {
    let input = services::settings::SiteInput {
        title: &form.title,
        description: &form.description,
        language: &form.language,
        timezone: &form.timezone,
    };
    match services::settings::save_site(&state.db, &current.user, &input).await {
        Ok(()) => Ok(Redirect::to("/admin/blog/info?saved=site").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                site_error: Some(key),
                site_values: Some(SiteValues {
                    title: form.title,
                    description: form.description,
                    language: form.language,
                    timezone: form.timezone,
                }),
                ..Messages::default()
            };
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            render(
                &state,
                &headers,
                &current,
                &csrf,
                status,
                Section::Info,
                false,
                messages,
            )
            .await
        }
    }
}

/// The form's values: what was typed, else the stored ones.
pub(super) fn site_context(site: &services::settings::Site, typed: Option<SiteValues>) -> Value {
    let values = typed.unwrap_or_else(|| SiteValues {
        title: site.title.clone(),
        description: site.description.clone(),
        language: site.language.code().to_string(),
        timezone: site.timezone_name.clone(),
    });
    context! {
        title => values.title,
        description => values.description,
        language => values.language,
        timezone => values.timezone,
    }
}

/// The regions of the time zone list: the first part of an IANA name such as
/// `Asia/Ho_Chi_Minh`. Older aliases (`US/Pacific`, `Etc/GMT-7`) are left out.
const ZONE_REGIONS: [&str; 9] = [
    "Africa",
    "America",
    "Antarctica",
    "Asia",
    "Atlantic",
    "Australia",
    "Europe",
    "Indian",
    "Pacific",
];

/// The time zone list: UTC first, then one group per region, each zone with its
/// city and its offset now (none on UTC itself). A `current` zone outside the list (an alias saved
/// before the list existed) is offered at the top, so saving keeps it.
pub(super) fn timezone_groups(locale: Locale, current: &str) -> Vec<Value> {
    let now = jiff::Timestamp::now();
    let db = jiff::tz::db();
    let option = |name: &str, label: String| {
        let offset = db
            .get(name)
            .ok()
            .filter(|_| name != "UTC")
            .map(|tz| format!(" (UTC{})", tz.to_offset(now)))
            .unwrap_or_default();
        context! { name => name, label => format!("{label}{offset}") }
    };
    let mut regions: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
    for zone in db.available() {
        let name = zone.as_str();
        let Some((region, city)) = name.split_once('/') else {
            continue;
        };
        if let Some(region) = ZONE_REGIONS.iter().find(|r| **r == region) {
            let city = city.replace('_', " ").replace('/', " / ");
            regions
                .entry(region)
                .or_default()
                .push((city, name.to_string()));
        }
    }
    let listed = |zone: &str| {
        zone == "UTC"
            || regions
                .values()
                .any(|zones| zones.iter().any(|(_, name)| name == zone))
    };
    let mut first = vec![option("UTC", "UTC".to_string())];
    let current = current.trim();
    if !current.is_empty() && !listed(current) {
        first.insert(0, option(current, current.to_string()));
    }
    let mut groups = vec![context! { label => "", zones => first }];
    for (region, mut zones) in regions {
        zones.sort();
        let label = super::text(
            locale,
            &format!("settings.tz_region_{}", region.to_lowercase()),
        );
        let zones: Vec<Value> = zones
            .into_iter()
            .map(|(city, name)| option(&name, city))
            .collect();
        groups.push(context! { label => label, zones => zones });
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(groups: &[Value]) -> Vec<String> {
        groups
            .iter()
            .flat_map(|g| {
                let zones = g.get_attr("zones").unwrap();
                zones
                    .try_iter()
                    .unwrap()
                    .map(|z| z.get_attr("name").unwrap().to_string())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn lists_every_region_zone_with_utc_first() {
        let groups = timezone_groups(Locale::En, "UTC");
        let all = names(&groups);
        assert_eq!(all[0], "UTC");
        assert!(all.contains(&"Asia/Ho_Chi_Minh".to_string()));
        assert!(all.contains(&"America/Argentina/Buenos_Aires".to_string()));
        assert!(
            !all.iter()
                .any(|n| n.starts_with("US/") || n.starts_with("Etc/"))
        );
        assert!(all.len() > 300, "{}", all.len());
        assert_eq!(groups.len(), 1 + ZONE_REGIONS.len());
        assert_eq!(groups[4].get_attr("label").unwrap().to_string(), "Asia");
        let asia = groups[4].get_attr("zones").unwrap();
        let hcm = asia
            .try_iter()
            .unwrap()
            .find(|z| z.get_attr("name").unwrap().to_string() == "Asia/Ho_Chi_Minh")
            .unwrap();
        assert_eq!(
            hcm.get_attr("label").unwrap().to_string(),
            "Ho Chi Minh (UTC+07)"
        );
    }

    #[test]
    fn keeps_a_saved_alias_at_the_top() {
        let all = names(&timezone_groups(Locale::En, "US/Pacific"));
        assert_eq!(all[..2], ["US/Pacific".to_string(), "UTC".to_string()]);
        let all = names(&timezone_groups(Locale::En, "Asia/Tokyo"));
        assert_eq!(all[0], "UTC");
        assert_eq!(all.iter().filter(|n| *n == "Asia/Tokyo").count(), 1);
    }
}
