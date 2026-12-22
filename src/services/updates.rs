//! The optional update check (Settings › System): once a day, while the
//! admin has switched it on, ask GitHub for the newest server release, remember
//! the answer and raise `update.available` once per newer version.
//! Off by default: nothing goes out until the switch is on.

use crate::security::permissions::Perm;
use crate::services::access;
use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::db::Db;
use crate::repo;
use crate::services::ServiceError;
use crate::services::notifications::{self, NotifyParts, Severity};
use crate::services::users::User;

/// The running version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where the releases are read, newest first. The repository also has
/// tags of its own tools (`fp-theme-kit-v…`), so GitHub's "latest" is not
/// necessarily a server release: [`server_release`] picks one.
pub const RELEASES_URL: &str =
    "https://api.github.com/repos/featherpost/featherpost/releases?per_page=30";
/// Linked when a release reply carries no usable page address.
const RELEASES_PAGE: &str = "https://github.com/featherpost/featherpost/releases";
/// "Check for new versions daily" (JSON bool, off when missing).
pub const UPDATE_CHECK_KEY: &str = "update_check";
/// The last check: [`Latest`] as JSON.
pub const UPDATE_LATEST_KEY: &str = "update_latest";
/// The last version `update.available` was raised for (JSON string).
pub const UPDATE_NOTIFIED_KEY: &str = "update_notified";
/// Time between checks.
pub const CHECK_EVERY: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);
/// The notification kind.
pub const KIND: &str = "update.available";

/// The latest release as GitHub reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Its tag, such as `v0.3.0`.
    pub tag: String,
    /// Its page.
    pub url: String,
    /// A pre-release (or a draft): never offered.
    pub prerelease: bool,
}

/// `major.minor.patch`, with an optional leading `v`; anything after a
/// `-` makes it a pre-release, which sorts below the same release
/// (`0.3.0-rc.1 < 0.3.0`). Pre-releases of one version compare equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: bool,
}

impl Version {
    /// The version of `s`, or `None` when it is not `[v]X.Y.Z[-…]`.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((core, _)) => (core, true),
            None => (s, false),
        };
        // Build metadata (`+…`) does not change the order.
        let core = core.split_once('+').map_or(core, |(c, _)| c);
        let mut parts = core.split('.');
        let mut number = || -> Option<u64> {
            let part = parts.next()?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse().ok()
        };
        let (major, minor, patch) = (number()?, number()?, number()?);
        if parts.next().is_some() {
            return None;
        }
        Some(Version {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// A pre-release (`-…`).
    pub fn is_pre(&self) -> bool {
        self.pre
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            // A release sorts above its own pre-releases.
            .then_with(|| other.pre.cmp(&self.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if self.pre {
            f.write_str("-pre")?;
        }
        Ok(())
    }
}

/// The release's version when it is a release (not a pre-release) newer
/// than `current`; `None` otherwise, or when either does not parse.
pub fn newer(current: &str, release: &Release) -> Option<Version> {
    if release.prerelease {
        return None;
    }
    let found = Version::parse(&release.tag)?;
    let current = Version::parse(current)?;
    (!found.pre && found > current).then_some(found)
}

/// The server release to compare with, from GitHub's list of releases:
/// the highest `vX.Y.Z` that is not a pre-release or a draft, else the
/// highest pre-release (which [`newer`] never offers). Tags that are not
/// `v` followed by a version, such as `fp-theme-kit-v1.0.0`, are skipped.
pub fn server_release(list: &serde_json::Value) -> Result<Release, String> {
    let items = list
        .as_array()
        .ok_or_else(|| "the reply is not a list of releases".to_string())?;
    let mut best: Option<(bool, Version, Release)> = None;
    for item in items {
        let Some(tag) = item["tag_name"].as_str() else {
            continue;
        };
        let Some(version) = tag.strip_prefix('v').and_then(Version::parse) else {
            continue;
        };
        let prerelease = version.is_pre()
            || item["prerelease"].as_bool().unwrap_or(false)
            || item["draft"].as_bool().unwrap_or(false);
        // A release ranks above every pre-release, then by version. Pre-releases
        // of one version compare equal: the first, the newest, is kept.
        let rank = (!prerelease, version);
        if best.as_ref().is_none_or(|(r, v, _)| rank > (*r, *v)) {
            let release = Release {
                tag: tag.to_string(),
                url: item["html_url"].as_str().unwrap_or_default().to_string(),
                prerelease,
            };
            best = Some((rank.0, rank.1, release));
        }
    }
    best.map(|(_, _, release)| release)
        .ok_or_else(|| "no server release found".to_string())
}

/// The result of the last check, as stored in `update_latest`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latest {
    /// The newer version found (`X.Y.Z`), if any.
    pub version: Option<String>,
    /// Its release page.
    pub url: Option<String>,
    /// When the check ran (RFC 3339).
    pub checked_at: Option<String>,
    /// Why the check failed, when it did.
    pub error: Option<String>,
}

/// What Settings › System shows on the version row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The switch is off, or no check ran yet.
    Unchecked,
    /// The last check found nothing newer.
    UpToDate { checked_at: jiff::Timestamp },
    /// A newer version is out.
    Available { version: String, url: String },
    /// The last check failed.
    Failed,
}

/// The switch (off when missing or unreadable).
pub async fn enabled(db: &Db) -> Result<bool, crate::services::ServiceError> {
    let raw = repo::settings::get_raw(&db.read, UPDATE_CHECK_KEY).await?;
    Ok(raw.is_some_and(|raw| raw.trim() == "true"))
}

/// The last check's result; an unreadable value reads as none.
pub async fn latest(db: &Db) -> anyhow::Result<Option<Latest>> {
    let raw = repo::settings::get_raw(&db.read, UPDATE_LATEST_KEY).await?;
    Ok(raw.and_then(|raw| serde_json::from_str(&raw).ok()))
}

/// The version row of Settings › System.
pub async fn status(db: &Db) -> Result<Status, crate::services::ServiceError> {
    if !enabled(db).await? {
        return Ok(Status::Unchecked);
    }
    let Some(latest) = latest(db).await? else {
        return Ok(Status::Unchecked);
    };
    if latest.error.is_some() {
        return Ok(Status::Failed);
    }
    let current = Version::parse(VERSION);
    if let (Some(found), Some(url)) = (&latest.version, &latest.url)
        && let (Some(found_v), Some(current)) = (Version::parse(found), current)
        && found_v > current
    {
        return Ok(Status::Available {
            version: found.clone(),
            url: url.clone(),
        });
    }
    let checked_at = latest
        .checked_at
        .as_deref()
        .and_then(|t| t.parse::<jiff::Timestamp>().ok());
    Ok(
        checked_at.map_or(Status::Unchecked, |checked_at| Status::UpToDate {
            checked_at,
        }),
    )
}

/// A check is due at `now`: the switch is on and the last check is at
/// least [`CHECK_EVERY`] old (or there was none).
pub async fn due(db: &Db, now: jiff::Timestamp) -> anyhow::Result<bool> {
    if !enabled(db).await? {
        return Ok(false);
    }
    let last = latest(db)
        .await?
        .and_then(|l| l.checked_at)
        .and_then(|t| t.parse::<jiff::Timestamp>().ok());
    Ok(last.is_none_or(|last| now.duration_since(last) >= CHECK_EVERY))
}

/// The release page to link: GitHub's own address, else the releases list.
fn release_page(url: &str) -> String {
    if url.starts_with("https://github.com/") && !url.contains(['"', '<', '>', ' ']) {
        url.to_string()
    } else {
        RELEASES_PAGE.to_string()
    }
}

/// Ask for the latest release and store the result in `update_latest`.
/// A newer version raises `update.available` (info, external) unless it
/// is the version last raised (`update_notified`), in the same
/// transaction. A failed request is logged and stored as the error; it
/// is not an error of this function (only the database is).
pub async fn check(parts: &NotifyParts<'_>, now: jiff::Timestamp) -> anyhow::Result<()> {
    let checked_at = crate::db::timestamp(now);
    let answer = parts.senders.latest_release().await;
    let release = match answer {
        Ok(release) => release,
        Err(err) => {
            tracing::warn!(error = %err, "update check failed");
            let previous = latest(parts.db).await?.unwrap_or_default();
            let stored = Latest {
                checked_at: Some(checked_at),
                error: Some(err),
                ..previous
            };
            repo::settings::set(&parts.db.write, UPDATE_LATEST_KEY, &stored).await?;
            return Ok(());
        }
    };
    let found = newer(VERSION, &release);
    let url = release_page(&release.url);
    let stored = Latest {
        version: found.map(|v| v.to_string()),
        url: found.map(|_| url.clone()),
        checked_at: Some(checked_at),
        error: None,
    };
    let notified: Option<String> = repo::settings::get_raw(&parts.db.read, UPDATE_NOTIFIED_KEY)
        .await?
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let raise = found
        .map(|v| v.to_string())
        .filter(|v| notified.as_deref() != Some(v.as_str()));
    let channels = match raise {
        Some(_) => notifications::channels(parts.db, parts.senders).await?,
        None => notifications::Channels::default(),
    };
    let mut tx = parts.db.write.begin().await?;
    repo::settings::set(&mut *tx, UPDATE_LATEST_KEY, &stored).await?;
    if let Some(version) = &raise {
        notifications::raise(
            &mut tx,
            KIND,
            Severity::Info,
            &json!({ "version": version, "url": url }),
            None,
            true,
            &channels,
        )
        .await?;
        repo::settings::set(&mut *tx, UPDATE_NOTIFIED_KEY, version).await?;
    }
    tx.commit().await?;
    if raise.is_some() && (channels.email || channels.telegram) {
        parts.wake.notify_one();
    }
    if let Some(version) = raise {
        tracing::info!(%version, "a new version is available");
    }
    Ok(())
}

/// Switch the daily check on or off; audited as `settings.system`.
/// Switching it on forgets the last result, so the first check runs at
/// the job's next tick (within 10 minutes).
pub async fn set_enabled(db: &Db, actor: &User, on: bool) -> Result<(), ServiceError> {
    access::require(actor, Perm::SettingsManage)?;
    let was = enabled(db).await?;
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::settings::set(&mut *tx, UPDATE_CHECK_KEY, &on).await?;
    if on && !was {
        repo::settings::delete(&mut *tx, UPDATE_LATEST_KEY).await?;
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "settings.system",
        Some("settings:system"),
        &json!({ "update_check": on }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_pages_stay_on_github() {
        let page = "https://github.com/featherpost/featherpost/releases/tag/v0.3.0";
        assert_eq!(release_page(page), page);
        assert_eq!(release_page("https://evil.example/x"), RELEASES_PAGE);
        assert_eq!(release_page(""), RELEASES_PAGE);
    }

    #[test]
    fn pre_releases_sort_below_their_release() {
        let rc = Version::parse("0.3.0-rc.1").unwrap();
        let release = Version::parse("0.3.0").unwrap();
        assert!(rc < release && rc.is_pre());
        assert_eq!(Version::parse("1.2.3+build").unwrap().to_string(), "1.2.3");
    }

    fn release(tag: &str, prerelease: bool, draft: bool) -> serde_json::Value {
        json!({
            "tag_name": tag,
            "html_url": format!("https://github.com/featherpost/featherpost/releases/tag/{tag}"),
            "prerelease": prerelease,
            "draft": draft,
        })
    }

    #[test]
    fn newest_server_release_wins_over_other_tags() {
        let list = json!([
            release("fp-theme-kit-v9.0.0", false, false),
            release("fpostctl-v1.0.0", false, false),
            release("v0.6.0", false, true),
            release("v0.5.0-rc.1", true, false),
            release("v0.4.1", false, false),
            release("v0.4.0", false, false),
        ]);
        let found = server_release(&list).unwrap();
        assert_eq!(found.tag, "v0.4.1");
        assert!(!found.prerelease);
        assert!(found.url.ends_with("/v0.4.1"));
    }

    #[test]
    fn only_pre_releases_give_the_newest_one_marked_pre() {
        let list = json!([
            release("fpostctl-v0.1.0", false, false),
            release("v0.4.0-rc.3", true, false),
            release("v0.4.0-rc.1", true, false),
        ]);
        let found = server_release(&list).unwrap();
        assert_eq!(found.tag, "v0.4.0-rc.3");
        assert!(found.prerelease);
        assert_eq!(newer("0.3.0", &found), None);
    }

    #[test]
    fn no_server_release_is_an_error() {
        assert!(server_release(&json!([release("fpostctl-v1.0.0", false, false)])).is_err());
        assert!(server_release(&json!([])).is_err());
        assert!(server_release(&json!({"message": "Not Found"})).is_err());
    }
}
