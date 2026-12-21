//! Page views: counted in memory while pages are served ([`Views`]),
//! written as sums per day by [`flush`], read back by [`stats`] and
//! [`totals`]. Nothing about a single visitor is kept.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use jiff::ToSpan;
use jiff::civil::Date;

use crate::db::Db;
use crate::repo;
pub use crate::repo::views::PostViews;
use crate::security::permissions::Perm;
use crate::services::posts::{self, AuthorFilter, Post};
use crate::services::users::User;
use crate::services::{ServiceError, access, settings};

/// Named referrer hosts kept per day (and between two writes); views from
/// any other host go to `''`, so made-up `Referer` headers cannot fill the
/// disk.
const MAX_HOSTS: usize = 200;
/// Days of referrers kept.
const REFERRER_KEEP_DAYS: i64 = 400;
/// Days in [`Period::days`], today included.
const STATS_DAYS: i64 = 30;
/// Posts and hosts in the "most" lists.
const TOP: i64 = 10;

/// Views not written yet.
#[derive(Debug, Default)]
struct Tally {
    site: i64,
    posts: HashMap<i64, i64>,
    hosts: HashMap<String, i64>,
}

impl Tally {
    fn add_host(&mut self, host: &str, views: i64) {
        if let Some(sum) = self.hosts.get_mut(host) {
            *sum += views;
            return;
        }
        let named = self.hosts.keys().filter(|h| !h.is_empty()).count();
        let host = if named < MAX_HOSTS { host } else { "" };
        *self.hosts.entry(host.to_string()).or_default() += views;
    }
}

/// The counter the public pages add to.
#[derive(Debug, Default)]
pub struct Views {
    tally: Mutex<Tally>,
    /// Held by [`flush`]: the write at shutdown waits for one in progress,
    /// and so does a site reset ([`Views::hold_writes`]).
    writing: tokio::sync::Mutex<()>,
}

impl Views {
    /// Count one view: of `post_id` when the page is a post, coming from
    /// the site `referrer` when that is known.
    pub fn record(&self, post_id: Option<i64>, referrer: Option<&str>) {
        let mut tally = self.lock();
        tally.site += 1;
        if let Some(id) = post_id {
            *tally.posts.entry(id).or_default() += 1;
        }
        if let Some(host) = referrer {
            tally.add_host(host, 1);
        }
    }

    /// Wait for a [`flush`] in progress and keep any other from starting
    /// until the guard is dropped. A site reset holds it across its commit
    /// and [`Views::discard`], so no flush can write views counted before
    /// the reset into the emptied tables.
    pub async fn hold_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.writing.lock().await
    }

    /// Drop the views not written yet (after a site reset: they belong to
    /// the traffic that was just cleared).
    pub fn discard(&self) {
        *self.lock() = Tally::default();
    }

    fn take(&self) -> Unwritten<'_> {
        Unwritten {
            views: self,
            tally: std::mem::take(&mut *self.lock()),
        }
    }

    fn put_back(&self, unwritten: Tally) {
        let mut tally = self.lock();
        tally.site += unwritten.site;
        for (id, views) in unwritten.posts {
            *tally.posts.entry(id).or_default() += views;
        }
        for (host, views) in unwritten.hosts {
            tally.add_host(&host, views);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Tally> {
        // Plain numbers: usable even after a panic elsewhere.
        self.tally.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Views taken to be written: dropped before that is done (an error, a
/// panic, a write cut off), they go back to the counter.
struct Unwritten<'a> {
    views: &'a Views,
    tally: Tally,
}

impl Drop for Unwritten<'_> {
    fn drop(&mut self) {
        self.views.put_back(std::mem::take(&mut self.tally));
    }
}

/// Write the views counted so far to the day of `now` in the site time
/// zone; returns how many. When that fails they stay counted, for the next
/// try.
pub async fn flush(db: &Db, views: &Views, now: jiff::Timestamp) -> Result<u64, ServiceError> {
    let _turn = views.writing.lock().await;
    let mut taken = views.take();
    if taken.tally.site == 0 {
        return Ok(0);
    }
    write(db, &taken.tally, now).await?;
    let written = std::mem::take(&mut taken.tally);
    Ok(written.site.unsigned_abs())
}

async fn write(db: &Db, tally: &Tally, now: jiff::Timestamp) -> Result<(), ServiceError> {
    let tz = settings::site(db).await?.timezone;
    let day = tz.to_datetime(now).date().to_string();
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::views::add_site(&mut *tx, &day, tally.site).await?;
    for (id, views) in &tally.posts {
        repo::views::add_post(&mut *tx, *id, &day, *views).await?;
    }
    let max = MAX_HOSTS as i64;
    for (host, views) in &tally.hosts {
        if !repo::views::add_referrer(&mut *tx, &day, host, *views, max).await? {
            repo::views::add_referrer(&mut *tx, &day, "", *views, max).await?;
        }
    }
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Views per day over the last 30 days, and the 30 days before when the
/// numbers cover them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Period {
    /// Today's views so far.
    pub today: i64,
    /// Today and the six days before.
    pub last_7_days: i64,
    /// The 30 days of `days` together.
    pub last_30_days: i64,
    /// One entry per day, oldest first, today last; 0 for a day without
    /// views.
    pub days: Vec<(Date, i64)>,
    /// The first day the numbers cover: the first day anything was counted
    /// (for a post, not before it was published); `None` before that.
    pub start: Option<Date>,
    /// The seven days before the last seven, when the numbers cover them.
    pub previous_7_days: Option<i64>,
    /// The 30 days before `days`, when the numbers cover them.
    pub previous_30_days: Option<i64>,
    /// Those 30 days one by one, oldest first.
    pub previous: Option<Vec<(Date, i64)>>,
}

/// The numbers of the last 30 days.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stats {
    /// The days and their sums.
    pub period: Period,
    /// The most viewed posts of the 30 days.
    pub top_posts: Vec<PostViews>,
    /// The hosts most readers came from in the 30 days (`''`: the rest);
    /// empty for someone who sees only their own posts.
    pub top_referrers: Vec<(String, i64)>,
}

/// The numbers of one post.
#[derive(Clone, Debug)]
pub struct PostStats {
    /// The post as stored.
    pub post: Post,
    /// All its views.
    pub total: i64,
    /// The day it was published, in the site time zone; `None` when it
    /// lost its date (a schedule cancelled after an unpublish).
    pub published: Option<Date>,
    /// Its author's display name, if the account is still there.
    pub author_name: Option<String>,
    pub period: Period,
}

/// The 60 days that end with `today` (in the site time zone), oldest first.
fn sixty_days(today: Date) -> Vec<Date> {
    (0..2 * STATS_DAYS)
        .rev()
        .map(|back| today.saturating_sub(back.days()))
        .collect()
}

fn parse_day(text: &str) -> Option<Date> {
    text.parse().ok()
}

/// Build a [`Period`] from the rows of the 60 days that end `today`.
fn period(dates: &[Date], rows: Vec<(String, i64)>, start: Option<Date>) -> Period {
    let found: HashMap<String, i64> = rows.into_iter().collect();
    let all: Vec<(Date, i64)> = dates
        .iter()
        .map(|date| (*date, found.get(&date.to_string()).copied().unwrap_or(0)))
        .collect();
    let split = all.len() - usize::try_from(STATS_DAYS).unwrap_or(30);
    let (before, days) = all.split_at(split);
    let sum = |range: &[(Date, i64)]| range.iter().map(|(_, views)| views).sum::<i64>();
    let last = |n: usize| sum(&days[days.len() - n..]);
    // An earlier period counts when the numbers start on or before its first day.
    let covers = |first: Date| start.is_some_and(|start| start <= first);
    let previous_7 = &days[days.len() - 14..days.len() - 7];
    let covered_30 = covers(before[0].0);
    Period {
        today: last(1),
        last_7_days: last(7),
        last_30_days: last(days.len()),
        previous_7_days: covers(previous_7[0].0).then(|| sum(previous_7)),
        previous_30_days: covered_30.then(|| sum(before)),
        previous: covered_30.then(|| before.to_vec()),
        days: days.to_vec(),
        start,
    }
}

/// The days of the last 30 days and the 30 before that `actor` may see.
async fn blog_period(db: &Db, actor: &User, now: jiff::Timestamp) -> Result<Period, ServiceError> {
    let tz = settings::site(db).await?.timezone;
    let dates = sixty_days(tz.to_datetime(now).date());
    let author_id = AuthorFilter::Any.author_id(actor);
    let rows = repo::views::by_day(&db.read, author_id, &dates[0].to_string()).await?;
    let start = repo::views::first_day(&db.read)
        .await?
        .as_deref()
        .and_then(parse_day);
    Ok(period(&dates, rows, start))
}

/// The days `actor` may see at `now`, without the lists of [`stats`] (for
/// the dashboard): every page of the blog, or their own posts.
pub async fn week(db: &Db, actor: &User, now: jiff::Timestamp) -> Result<Period, ServiceError> {
    blog_period(db, actor, now).await
}

/// The views `actor` may see at `now`: every page of the blog for those who
/// may edit anybody's posts, else their own posts. Up to a minute behind.
pub async fn stats(db: &Db, actor: &User, now: jiff::Timestamp) -> Result<Stats, ServiceError> {
    let period = blog_period(db, actor, now).await?;
    let author_id = AuthorFilter::Any.author_id(actor);
    let since = period.days[0].0.to_string();
    Ok(Stats {
        top_posts: repo::views::top_posts(&db.read, author_id, &since, TOP).await?,
        top_referrers: if access::can(actor, Perm::PostEditAny) {
            repo::views::top_referrers(&db.read, &since, TOP).await?
        } else {
            Vec::new()
        },
        period,
    })
}

/// Whether a post has statistics: it was published (an unpublished post
/// keeps its date) or has views, and is not waiting for its schedule. A post
/// in the trash keeps them. The post list and [`post_stats`] both ask this.
pub fn has_stats(status: &str, published_at: Option<&str>, views: i64) -> bool {
    status != "scheduled" && (published_at.is_some() || views > 0)
}

/// The numbers of post `id` at `now`. `NotFound` for the About page, for a
/// post without statistics ([`has_stats`]) and for a post `actor` may not
/// see.
pub async fn post_stats(
    db: &Db,
    actor: &User,
    id: i64,
    now: jiff::Timestamp,
) -> Result<PostStats, ServiceError> {
    let post = posts::get(db, actor, id).await?;
    if post.placement != "post" {
        return Err(ServiceError::NotFound);
    }
    let total = repo::views::totals(&db.read, None, &[id])
        .await?
        .first()
        .map_or(0, |(_, views)| *views);
    if !has_stats(&post.status, post.published_at.as_deref(), total) {
        return Err(ServiceError::NotFound);
    }
    let tz = settings::site(db).await?.timezone;
    let published = post
        .published_at
        .as_deref()
        .and_then(|at| at.parse::<jiff::Timestamp>().ok())
        .map(|at| tz.to_datetime(at).date());
    let dates = sixty_days(tz.to_datetime(now).date());
    let rows = repo::views::post_by_day(&db.read, id, &dates[0].to_string()).await?;
    let counted = repo::views::first_day(&db.read)
        .await?
        .as_deref()
        .and_then(parse_day);
    // Without a date (a schedule was cancelled after an unpublish), the
    // numbers start with its first view.
    let begin = match published {
        Some(day) => Some(day),
        None => repo::views::first_post_day(&db.read, id)
            .await?
            .as_deref()
            .and_then(parse_day),
    };
    let start = match (counted, begin) {
        (Some(counted), Some(begin)) => Some(counted.max(begin)),
        _ => None,
    };
    let author_name = match post.author_id {
        Some(id) => repo::users::find_by_id(&db.read, id)
            .await?
            .map(|u| u.display_name),
        None => None,
    };
    Ok(PostStats {
        period: period(&dates, rows, start),
        published,
        author_name,
        total,
        post,
    })
}

/// All views of each of the posts `ids` that `actor` may see; a post
/// without views, or somebody else's for an author, is left out.
pub async fn totals(db: &Db, actor: &User, ids: &[i64]) -> Result<HashMap<i64, i64>, ServiceError> {
    let author_id = AuthorFilter::Any.author_id(actor);
    let rows = repo::views::totals(&db.read, author_id, ids).await?;
    Ok(rows.into_iter().collect())
}

/// Delete referrers older than 400 days; returns how many rows.
pub async fn purge_referrers(db: &Db, now: jiff::Timestamp) -> Result<u64, ServiceError> {
    let today = jiff::tz::TimeZone::UTC.to_datetime(now).date();
    let first_kept = today.saturating_sub(REFERRER_KEEP_DAYS.days());
    Ok(repo::views::delete_referrers_before(&db.write, &first_kept.to_string()).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

    #[tokio::test]
    async fn discard_drops_pending_views() {
        let (_dir, db) = test_db().await;
        let views = Views::default();
        views.record(None, Some("x.org"));
        views.record(None, None);
        views.discard();
        assert_eq!(
            flush(&db, &views, at("2026-12-01T10:00:00Z"))
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn a_flush_waits_while_writes_are_held() {
        let (_dir, db) = test_db().await;
        let views = std::sync::Arc::new(Views::default());
        views.record(None, Some("x.org"));
        let held = views.hold_writes().await;
        let flushing = tokio::spawn({
            let (db, views) = (db.clone(), views.clone());
            async move { flush(&db, &views, at("2026-12-01T10:00:00Z")).await }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        // The flush has not taken the views: dropped now, nothing is written.
        assert!(!flushing.is_finished());
        views.discard();
        drop(held);
        assert_eq!(flushing.await.unwrap().unwrap(), 0);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM site_views")
            .fetch_one(&db.read)
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }

    fn at(text: &str) -> jiff::Timestamp {
        text.parse().unwrap()
    }

    fn user(id: i64, role: &str) -> User {
        User {
            id,
            username: format!("u{id}"),
            display_name: format!("U{id}"),
            password_hash: None,
            role: role.to_string(),
            locale: None,
            color_mode: "system".to_string(),
            disabled_at: None,
            last_login_at: None,
        }
    }

    /// Users 1 (admin) and 2 (author); post 1 of user 1, post 2 of user 2.
    async fn seed(db: &Db) {
        for sql in [
            "INSERT INTO users (id, username, display_name, role) \
             VALUES (1, 'a', 'A', 'admin'), (2, 'b', 'B', 'author')",
            "INSERT INTO posts (id, author_id, title) VALUES (1, 1, 'One'), (2, 2, 'Two')",
        ] {
            sqlx::query(sql).execute(&db.write).await.unwrap();
        }
    }

    async fn rows(db: &Db, sql: &'static str) -> Vec<(String, i64)> {
        sqlx::query_as(sql).fetch_all(&db.read).await.unwrap()
    }

    #[tokio::test]
    async fn views_add_up_on_the_day_of_the_site_time_zone() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        repo::settings::set(&db.write, "site_timezone", "Asia/Ho_Chi_Minh")
            .await
            .unwrap();
        let views = Views::default();
        views.record(Some(1), None);
        // 16:59 UTC is 23:59 in Vietnam, 17:00 is the next day.
        assert_eq!(
            flush(&db, &views, at("2026-12-21T16:59:00Z"))
                .await
                .unwrap(),
            1
        );
        views.record(Some(1), None);
        views.record(None, None);
        flush(&db, &views, at("2026-12-21T17:00:00Z"))
            .await
            .unwrap();
        views.record(Some(1), None);
        flush(&db, &views, at("2026-12-21T17:01:00Z"))
            .await
            .unwrap();
        assert_eq!(
            flush(&db, &views, at("2026-12-21T17:02:00Z"))
                .await
                .unwrap(),
            0
        );
        let day = |d: &str, n| (d.to_string(), n);
        assert_eq!(
            rows(&db, "SELECT day, views FROM site_views ORDER BY day").await,
            [day("2026-12-21", 1), day("2026-12-22", 3)]
        );
        assert_eq!(
            rows(&db, "SELECT day, views FROM post_views ORDER BY day").await,
            [day("2026-12-21", 1), day("2026-12-22", 2)]
        );
    }

    #[tokio::test]
    async fn a_purged_post_does_not_block_the_write() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        let views = Views::default();
        views.record(Some(1), None);
        views.record(Some(99), None);
        flush(&db, &views, at("2026-12-21T10:00:00Z"))
            .await
            .unwrap();
        assert_eq!(rows(&db, "SELECT day, views FROM site_views").await[0].1, 2);
        assert_eq!(
            rows(&db, "SELECT day, views FROM post_views").await.len(),
            1
        );
        // Its views go with a post.
        sqlx::query("DELETE FROM posts WHERE id = 1")
            .execute(&db.write)
            .await
            .unwrap();
        assert!(
            rows(&db, "SELECT day, views FROM post_views")
                .await
                .is_empty()
        );
        assert_eq!(rows(&db, "SELECT day, views FROM site_views").await[0].1, 2);
    }

    #[tokio::test]
    async fn hosts_are_capped_per_day() {
        let (_dir, db) = test_db().await;
        let views = Views::default();
        let now = at("2026-12-21T10:00:00Z");
        for n in 0..MAX_HOSTS + 50 {
            views.record(None, Some(&format!("h{n}.example")));
        }
        assert_eq!(views.lock().hosts.len(), MAX_HOSTS + 1);
        flush(&db, &views, now).await.unwrap();
        // A later write the same day: a known host adds up, a new one joins the rest.
        views.record(None, Some("h0.example"));
        views.record(None, Some("new.example"));
        flush(&db, &views, now).await.unwrap();
        let kept = rows(&db, "SELECT host, views FROM referrer_views").await;
        assert_eq!(kept.len(), MAX_HOSTS + 1);
        assert!(kept.contains(&(String::new(), 51)), "{kept:?}");
        assert!(kept.contains(&("h0.example".to_string(), 2)));
    }

    #[tokio::test]
    async fn a_failed_write_keeps_the_numbers() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        let views = Views::default();
        let now = at("2026-12-21T10:00:00Z");
        views.record(Some(1), Some("a.example"));
        sqlx::query("ALTER TABLE referrer_views RENAME TO away")
            .execute(&db.write)
            .await
            .unwrap();
        assert!(flush(&db, &views, now).await.is_err());
        assert!(
            rows(&db, "SELECT day, views FROM site_views")
                .await
                .is_empty()
        );
        views.record(Some(1), Some("a.example"));
        sqlx::query("ALTER TABLE away RENAME TO referrer_views")
            .execute(&db.write)
            .await
            .unwrap();
        assert_eq!(flush(&db, &views, now).await.unwrap(), 2);
        assert_eq!(
            rows(&db, "SELECT host, views FROM referrer_views").await,
            [("a.example".to_string(), 2)]
        );
        assert_eq!(rows(&db, "SELECT day, views FROM post_views").await[0].1, 2);
    }

    #[tokio::test]
    async fn a_write_cut_off_keeps_the_numbers() {
        let (_dir, db) = test_db().await;
        let views = Views::default();
        let now = at("2026-12-21T10:00:00Z");
        views.record(None, None);
        // The only write connection is taken: the write waits, then is dropped.
        let busy = db.write.acquire().await.unwrap();
        let cut = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            flush(&db, &views, now),
        );
        assert!(cut.await.is_err());
        drop(busy);
        assert_eq!(flush(&db, &views, now).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn an_author_sees_only_their_own_posts() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        let views = Views::default();
        for (text, post) in [
            ("2026-11-21T10:00:00Z", Some(2)), // 30 days ago: just outside
            ("2026-11-22T10:00:00Z", Some(2)), // the first day shown
            ("2026-12-14T10:00:00Z", Some(1)), // outside the 7 days
            ("2026-12-15T10:00:00Z", Some(1)),
            ("2026-12-21T10:00:00Z", None),
            ("2026-12-21T10:00:00Z", Some(2)),
        ] {
            views.record(post, Some("a.example"));
            flush(&db, &views, at(text)).await.unwrap();
        }
        let now = at("2026-12-21T12:00:00Z");
        for role in ["admin", "editor"] {
            let all = stats(&db, &user(1, role), now).await.unwrap();
            let p = &all.period;
            assert_eq!((p.today, p.last_7_days, p.last_30_days), (2, 3, 5));
            assert_eq!(p.days.len(), 30);
            assert_eq!(p.days[0], (jiff::civil::date(2026, 11, 22), 1));
            assert_eq!(p.days[29], (jiff::civil::date(2026, 12, 21), 2));
            let top: Vec<(i64, i64)> = all.top_posts.iter().map(|p| (p.id, p.views)).collect();
            assert_eq!(top, [(2, 2), (1, 2)]);
            assert_eq!(all.top_referrers, [("a.example".to_string(), 5)]);
        }
        let author = user(2, "author");
        let own = stats(&db, &author, now).await.unwrap();
        let p = &own.period;
        assert_eq!((p.today, p.last_7_days, p.last_30_days), (1, 1, 2));
        assert_eq!(own.top_posts.len(), 1);
        assert!(own.top_referrers.is_empty());

        let all = totals(&db, &user(1, "admin"), &[1, 2, 3]).await.unwrap();
        assert_eq!(all, HashMap::from([(1, 2), (2, 3)]));
        let own = totals(&db, &author, &[1, 2, 3]).await.unwrap();
        assert_eq!(own, HashMap::from([(2, 3)]));
    }

    fn day(y: i16, m: i8, d: i8) -> jiff::civil::Date {
        jiff::civil::date(y, m, d)
    }

    #[tokio::test]
    async fn the_earlier_period_comes_with_the_numbers() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        let mut d = day(2026, 10, 1);
        while d <= day(2026, 12, 21) {
            repo::views::add_site(&db.write, &d.to_string(), 3)
                .await
                .unwrap();
            d = d.tomorrow().unwrap();
        }
        let s = stats(&db, &user(1, "admin"), at("2026-12-21T05:00:00Z"))
            .await
            .unwrap();
        let p = s.period;
        assert_eq!(p.last_7_days, 21);
        assert_eq!(p.previous_7_days, Some(21));
        assert_eq!(p.previous_30_days, Some(90));
        assert_eq!(p.start, Some(day(2026, 10, 1)));
        let previous = p.previous.unwrap();
        assert_eq!(previous.len(), 30);
        assert_eq!(previous[0], (day(2026, 10, 23), 3));
        assert_eq!(previous[29].0, day(2026, 11, 21));
    }

    #[tokio::test]
    async fn no_comparison_before_counting_started() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        for d in ["2026-12-15", "2026-12-21"] {
            repo::views::add_site(&db.write, d, 2).await.unwrap();
        }
        let p = stats(&db, &user(1, "admin"), at("2026-12-21T05:00:00Z"))
            .await
            .unwrap()
            .period;
        assert_eq!(p.start, Some(day(2026, 12, 15)));
        assert_eq!(p.last_7_days, 4);
        assert_eq!((p.previous_7_days, p.previous_30_days), (None, None));
        assert!(p.previous.is_none());
    }

    #[tokio::test]
    async fn a_post_starts_on_its_publish_day() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        sqlx::query(
            "UPDATE posts SET status = 'published', slug = 'one', \
             published_at = '2026-12-11T09:00:00Z' WHERE id = 1",
        )
        .execute(&db.write)
        .await
        .unwrap();
        repo::views::add_site(&db.write, "2026-10-01", 1)
            .await
            .unwrap();
        repo::views::add_post(&db.write, 1, "2026-12-12", 4)
            .await
            .unwrap();
        repo::views::add_post(&db.write, 1, "2026-12-21", 2)
            .await
            .unwrap();
        let s = post_stats(&db, &user(1, "admin"), 1, at("2026-12-21T05:00:00Z"))
            .await
            .unwrap();
        assert_eq!(s.post.id, 1);
        assert_eq!(s.total, 6);
        let p = s.period;
        assert_eq!(p.start, Some(day(2026, 12, 11)));
        assert_eq!((p.today, p.last_30_days), (2, 6));
        assert_eq!((p.previous_7_days, p.previous_30_days), (None, None));
    }

    #[tokio::test]
    async fn post_stats_hide_other_authors_and_the_about_page() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        let now = at("2026-12-21T05:00:00Z");
        assert!(matches!(
            post_stats(&db, &user(2, "author"), 1, now).await,
            Err(ServiceError::NotFound)
        ));
        sqlx::query(
            "INSERT INTO posts (id, author_id, title, placement) VALUES (3, 1, 'About', 'about')",
        )
        .execute(&db.write)
        .await
        .unwrap();
        assert!(matches!(
            post_stats(&db, &user(1, "admin"), 3, now).await,
            Err(ServiceError::NotFound)
        ));
        sqlx::query("UPDATE posts SET status = 'published', published_at = '2026-12-01T00:00:00Z' WHERE id = 1")
            .execute(&db.write)
            .await
            .unwrap();
        assert!(post_stats(&db, &user(1, "admin"), 1, now).await.is_ok());
    }

    #[tokio::test]
    async fn an_unpublished_post_has_no_stats() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        assert!(matches!(
            post_stats(&db, &user(1, "admin"), 1, at("2026-12-21T05:00:00Z")).await,
            Err(ServiceError::NotFound)
        ));
    }

    #[tokio::test]
    async fn the_week_matches_the_stats() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        for d in ["2026-12-01", "2026-12-15", "2026-12-21"] {
            repo::views::add_site(&db.write, d, 4).await.unwrap();
        }
        let now = at("2026-12-21T05:00:00Z");
        let week = week(&db, &user(1, "admin"), now).await.unwrap();
        assert_eq!(
            (week.today, week.last_7_days, week.last_30_days),
            (4, 8, 12)
        );
        assert_eq!(week.start, Some(day(2026, 12, 1)));
        // The author has no posts with views.
        let own = super::week(&db, &user(2, "author"), now).await.unwrap();
        assert_eq!(own.last_30_days, 0);
    }

    #[tokio::test]
    async fn a_scheduled_post_has_no_stats() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        sqlx::query("UPDATE posts SET status = 'scheduled', published_at = '2026-12-30T00:00:00Z' WHERE id = 1")
            .execute(&db.write)
            .await
            .unwrap();
        assert!(matches!(
            post_stats(&db, &user(1, "admin"), 1, at("2026-12-21T05:00:00Z")).await,
            Err(ServiceError::NotFound)
        ));
    }

    #[test]
    fn which_posts_have_stats() {
        assert!(has_stats("published", Some("2026-12-01T00:00:00Z"), 0));
        assert!(has_stats("draft", Some("2026-12-01T00:00:00Z"), 0)); // unpublished
        assert!(has_stats("draft", None, 3)); // lost its date, has views
        assert!(!has_stats("draft", None, 0));
        assert!(!has_stats("scheduled", Some("2026-12-30T00:00:00Z"), 3));
    }

    #[tokio::test]
    async fn a_post_that_lost_its_date_starts_with_its_first_view() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        repo::views::add_site(&db.write, "2026-10-01", 1)
            .await
            .unwrap();
        repo::views::add_post(&db.write, 1, "2026-12-10", 3)
            .await
            .unwrap();
        let s = post_stats(&db, &user(1, "admin"), 1, at("2026-12-21T05:00:00Z"))
            .await
            .unwrap();
        assert_eq!(s.published, None);
        assert_eq!(s.period.start, Some(day(2026, 12, 10)));
        assert_eq!(s.total, 3);
    }

    #[tokio::test]
    async fn views_do_not_count_as_content() {
        let (_dir, db) = test_db().await;
        seed(&db).await;
        let seq = || async { repo::backups::content_seq(&db.read).await.unwrap() };
        let before = seq().await;
        let views = Views::default();
        views.record(Some(1), Some("a.example"));
        flush(&db, &views, at("2026-12-21T10:00:00Z"))
            .await
            .unwrap();
        assert_eq!(seq().await, before);
    }
}
