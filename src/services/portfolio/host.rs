//! The portfolio's own domain (`me.example.com`), set in the admin. Without
//! one the page is at `/portfolio` of the blog.

use serde_json::json;

use super::PortfolioParts;
use crate::config::{Config, DeployMode, Site};
use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::users::User;
use crate::services::{ServiceError, access, detached};

/// The page's own domain; `None` without one, and always in local mode,
/// where one address answers for every host.
pub async fn own_host(cfg: &Config, db: &Db) -> Result<Option<String>, ServiceError> {
    if cfg.mode == DeployMode::Local {
        return Ok(None);
    }
    // A host the configuration gives to the blog since it was saved here
    // stays the blog's.
    Ok(repo::portfolio::get(&db.read)
        .await?
        .host
        .filter(|host| cfg.classify(Some(host)) == Site::Unknown))
}

/// The post that is the published page, if any.
pub async fn published_id(db: &Db) -> Result<Option<i64>, ServiceError> {
    if !repo::portfolio::is_published(&db.read).await? {
        return Ok(None);
    }
    Ok(repo::portfolio::find_post(&db.read).await?.map(|p| p.id))
}

/// Set the page's own domain; empty for none. A name that is no domain is
/// refused (`error.portfolio_host_invalid`), and so is one of the blog's own
/// (`error.portfolio_host_taken`).
pub async fn set_host(
    parts: &PortfolioParts<'_>,
    cfg: &Config,
    actor: &User,
    input: &str,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::BlogManage)?;
    if cfg.mode == DeployMode::Local {
        return Err(ServiceError::NotFound);
    }
    let host = parse(input)?;
    if host
        .as_deref()
        .is_some_and(|host| cfg.classify(Some(host)) != Site::Unknown)
    {
        return Err(refused("error.portfolio_host_taken"));
    }
    let (owned, actor) = (parts.owned(), actor.clone());
    detached(async move {
        let mut tx = owned.db.write.begin().await.map_err(anyhow::Error::from)?;
        if repo::portfolio::get(&mut *tx).await?.host == host {
            return Ok(());
        }
        repo::portfolio::set_host(&mut *tx, host.as_deref()).await?;
        repo::audit::insert(
            &mut *tx,
            Some(actor.id),
            "portfolio.host",
            Some("portfolio_page"),
            &json!({ "host": host }),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        owned.pages.clear_pages();
        Ok(())
    })
    .await
}

fn refused(key: &'static str) -> ServiceError {
    ServiceError::Refused { key, detail: None }
}

/// The domain in what was typed, as a `Host` header has it: lowercase, and
/// in ASCII (`xn--…`) for a name with other letters. A pasted address
/// (`https://me.example.com/`) is its domain.
fn parse(input: &str) -> Result<Option<String>, ServiceError> {
    let invalid = || refused("error.portfolio_host_invalid");
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    let name = input
        .split_once("://")
        .map_or(input, |(_, rest)| rest)
        .trim_end_matches('/');
    let url::Host::Domain(host) = url::Host::parse(name).map_err(|_| invalid())? else {
        return Err(invalid());
    };
    let host = host.trim_end_matches('.').to_string();
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let valid = host.len() <= 253 && host.contains('.') && host.split('.').all(label);
    valid.then_some(Some(host)).ok_or_else(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_typed_becomes_a_host() {
        for (typed, host) in [
            ("", None),
            ("  ", None),
            ("me.example.com", Some("me.example.com")),
            (" ME.Example.com. ", Some("me.example.com")),
            ("https://me.example.com/", Some("me.example.com")),
            ("tôi.example.com", Some("xn--ti-8ja.example.com")),
        ] {
            assert_eq!(parse(typed).unwrap().as_deref(), host, "{typed:?}");
        }
    }

    #[test]
    fn what_is_no_domain_is_refused() {
        for typed in [
            "localhost",
            "me",
            "192.168.1.5",
            "[::1]",
            "me.example.com:8080",
            "me.example.com/cv",
            "me example.com",
            "a..example.com",
            "-a.example.com",
            "a_b.example.com",
            "*.example.com",
            "me.example.com; script-src *",
            "user@me.example.com",
        ] {
            assert!(
                matches!(
                    parse(typed),
                    Err(ServiceError::Refused {
                        key: "error.portfolio_host_invalid",
                        ..
                    })
                ),
                "{typed:?}"
            );
        }
    }
}
