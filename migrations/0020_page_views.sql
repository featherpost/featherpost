-- Page views per day, summed (nothing about a single visitor). `day` is the
-- date in the site time zone, YYYY-MM-DD. These tables are not content: no
-- content_version triggers, so a view never makes a scheduled backup run.
CREATE TABLE site_views (
    day   TEXT PRIMARY KEY NOT NULL,
    views INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE post_views (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    day     TEXT NOT NULL,
    views   INTEGER NOT NULL,
    PRIMARY KEY (post_id, day)
) STRICT, WITHOUT ROWID;
CREATE INDEX post_views_day ON post_views (day);

-- The host a reader came from; '' gathers the hosts past the daily limit.
CREATE TABLE referrer_views (
    day   TEXT NOT NULL,
    host  TEXT NOT NULL,
    views INTEGER NOT NULL,
    PRIMARY KEY (day, host)
) STRICT, WITHOUT ROWID;
