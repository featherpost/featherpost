# Database

## 1. Engine and connection settings

SQLite (bundled through `sqlx` 0.9, so the system library version does not matter).

| Setting | Value | Why |
|---------|-------|-----|
| `journal_mode` | `WAL` | readers do not block the writer |
| `synchronous` | `NORMAL` | safe with WAL, much faster than `FULL` |
| `foreign_keys` | `ON` | enforce relations |
| `busy_timeout` | 5 s | wait instead of failing under brief contention |
| Write pool | 1 connection | SQLite has a single writer; serialising avoids `SQLITE_BUSY` |
| Read pool | 4 connections, `read_only` | concurrent reads |

On shutdown the app runs `PRAGMA wal_checkpoint(TRUNCATE)` and closes both pools.

**Location.** `DATABASE_PATH`, default `$DATA_DIR/featherpost.db`. Must be on a local disk (not NFS or other network filesystems) because SQLite locking depends on it.

## 2. Migrations

- Files in `migrations/`, named `NNNN_description.sql` (four digits, increasing), embedded at compile time with `sqlx::migrate!`.
- Applied automatically at startup and by `fpost migrate`.
- **Released migrations are never edited.** Fix mistakes with a new migration.
- Migrations only move forward; there are no down migrations. Instead, before applying pending migrations to an existing database, the app writes a consistent copy with `VACUUM INTO` to `$DATA_DIR/backups/pre-migrate-<applied>-to-<known>-<unix-time>.db` (written as `.partial`, then renamed). A copy for the same `<applied>-to-<known>` is written once, so a failing migration in a restart loop does not fill the disk; start-up stops if the disk lacks the database size plus 64 MiB; after a new copy only the three newest are kept, and a leftover `.partial` is removed.
- CI runs an upgrade test (`tests/upgrade.rs`): every database in `tests/fixtures/upgrade/`, one per release, is copied, migrated to the current version and checked (content renders, counts match); the fixture file itself must stay byte for byte unchanged. Each release adds its fixture with `cargo run --example upgrade_fixture`; existing fixtures are never edited (see the README there).

## 3. Naming and style rules

- Tables: plural `snake_case` (`posts`, `post_revisions`); join tables `a_b` (`post_tags`).
- Primary key `id INTEGER PRIMARY KEY`; foreign keys `<table_singular>_id`.
- Timestamps are UTC ISO-8601 text: `strftime('%Y-%m-%dT%H:%M:%fZ','now')`. Columns end in `_at`.
- Soft delete with `deleted_at TEXT NULL`; queries for public content always filter `deleted_at IS NULL`.
- Booleans are `INTEGER` 0/1 named `is_…`/`has_…`.
- JSON values are stored as `TEXT` and documented here.
- New tables use `STRICT`.
- Enumerations use `TEXT` with a `CHECK (… IN (…))` constraint.

## 4. Current schema (implemented)

```sql
-- 0001_init.sql
CREATE TABLE settings (
    key        TEXT PRIMARY KEY NOT NULL,
    value      TEXT NOT NULL,              -- JSON
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
-- seeded: site_title = "Featherpost"

-- 0002_auth.sql
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE COLLATE NOCASE,  -- 0005: renamed from email
    display_name  TEXT NOT NULL,
    password_hash TEXT,
    role          TEXT NOT NULL DEFAULT 'admin' CHECK (role IN ('admin', 'editor', 'author')),
    locale        TEXT CHECK (locale IN ('en', 'vi')),
    color_mode    TEXT NOT NULL DEFAULT 'system' CHECK (color_mode IN ('light', 'dark', 'system')),
    password_changed_at TEXT,
    disabled_at   TEXT,
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE TABLE sessions (
    id           TEXT PRIMARY KEY NOT NULL,          -- SHA-256 hex of the cookie value
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    expires_at   TEXT NOT NULL                       -- absolute: created_at + 30 days
) STRICT;
CREATE INDEX sessions_user_id ON sessions (user_id);

CREATE TABLE audit_log (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    action     TEXT NOT NULL,
    target     TEXT,
    detail     TEXT NOT NULL DEFAULT '{}',          -- JSON
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE INDEX audit_log_created_at ON audit_log (created_at);

-- 0006_site_images.sql: the blog's logo and page icon, kept in the
-- database so backups and exports carry them; 0017 rebuilt it to allow
-- the cover (its position is the setting `site_cover_position`)
CREATE TABLE site_images (
    kind          TEXT PRIMARY KEY NOT NULL CHECK (kind IN ('logo', 'icon', 'cover')),
    content_type  TEXT NOT NULL,      -- image/png, image/jpeg, image/webp, image/x-icon
    bytes         BLOB NOT NULL,      -- as uploaded, at most 2 MB (the cover 5 MB)
    width         INTEGER NOT NULL,
    height        INTEGER NOT NULL,
    hash          TEXT NOT NULL,      -- SHA-256 hex; the first 16 chars are in the URL
    original_name TEXT NOT NULL,
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

-- 0008_html_posts.sql: static HTML posts. An HTML post is a posts row with
-- kind 'html'; each upload is an immutable version whose files live in
-- DATA_DIR/pages/<post_id>/v<version>/ (derived from the row, not stored)
ALTER TABLE posts ADD COLUMN display_mode TEXT NOT NULL DEFAULT 'embedded'
    CHECK (display_mode IN ('embedded', 'fullscreen'));
ALTER TABLE posts ADD COLUMN current_html_version_id INTEGER; -- no FK (circular), kept by services

CREATE TABLE html_page_versions (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    post_id    INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    version    INTEGER NOT NULL,                -- 1, 2, … per post
    entry_file TEXT NOT NULL,                   -- entry page inside the version folder
    file_count INTEGER NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256     TEXT NOT NULL,                   -- of the upload, lowercase hex
    skipped    TEXT NOT NULL DEFAULT '[]',      -- JSON array of paths not stored
    word_count INTEGER NOT NULL DEFAULT 0,      -- words of the entry page's text
    excerpt    TEXT NOT NULL DEFAULT '',        -- start of that text, <= 300 chars
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    UNIQUE (post_id, version)
) STRICT;

-- 0009_media.sql: stored images (pulled forward from v0.3 for import).
-- Files live in DATA_DIR/media/<path>; the same bytes are one file and one
-- row (content-addressed by sha256); an upload never rewrites a file (only the
-- recompress tool does, see decision 76).
CREATE TABLE media (
    id            INTEGER PRIMARY KEY,
    sha256        TEXT NOT NULL UNIQUE,            -- lowercase hex of the bytes
    path          TEXT NOT NULL UNIQUE,            -- 'aa/<sha256>.<ext>' under DATA_DIR/media
    kind          TEXT NOT NULL DEFAULT 'image' CHECK (kind IN ('image')),
    mime          TEXT NOT NULL CHECK (mime IN ('image/png', 'image/jpeg', 'image/gif', 'image/webp')),
    size_bytes    INTEGER NOT NULL,
    width         INTEGER NOT NULL,
    height        INTEGER NOT NULL,
    original_name TEXT NOT NULL,
    alt           TEXT NOT NULL DEFAULT '',
    uploaded_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

-- Which posts use which file. Rows are only added while a post exists
-- (older revisions can be restored); they go with the post on purge.
CREATE TABLE post_media (
    post_id  INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE RESTRICT,
    PRIMARY KEY (post_id, media_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX post_media_media ON post_media (media_id, post_id);

-- 0010_media_library.sql: image variants, cleaning state, post covers.
ALTER TABLE media ADD COLUMN variants TEXT;              -- JSON, NULL = not processed
ALTER TABLE media ADD COLUMN variant_error TEXT;
ALTER TABLE media ADD COLUMN variant_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE media ADD COLUMN clean INTEGER NOT NULL DEFAULT 0 CHECK (clean IN (0, 1));
CREATE INDEX media_created ON media (created_at DESC, id DESC);
CREATE INDEX media_pending ON media (id) WHERE variants IS NULL OR clean = 0;
ALTER TABLE posts ADD COLUMN cover_media_id INTEGER REFERENCES media(id) ON DELETE RESTRICT;

-- 0011_storage_notifications.sql: in-admin notifications and their email /
-- Telegram deliveries, storage cleanup runs, and the recompression mark.
CREATE TABLE notifications (
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL,   -- disk.level, post.scheduled_published, theme.installed, cleanup.finished, update.available, backup.failed, backup.check_ok, backup.check_failed, backup.stale, backup.unconfigured, account.google_linked, db.integrity_failed, theme.render_failed, alerts.delivery_failed
    severity   TEXT NOT NULL CHECK (severity IN ('info', 'warning', 'critical')),
    params     TEXT NOT NULL DEFAULT '{}',   -- JSON for the catalog strings and the link
    read_at    TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE INDEX notifications_created ON notifications (created_at DESC, id DESC);
CREATE INDEX notifications_unread ON notifications (id) WHERE read_at IS NULL;

CREATE TABLE notification_deliveries (
    id              INTEGER PRIMARY KEY,
    notification_id INTEGER NOT NULL REFERENCES notifications(id) ON DELETE CASCADE,
    channel         TEXT NOT NULL CHECK (channel IN ('email', 'telegram')),
    status          TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'sent', 'failed')),
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_try_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_error      TEXT,
    sent_at         TEXT
) STRICT;
CREATE INDEX notification_deliveries_due ON notification_deliveries (next_try_at) WHERE status = 'pending';

CREATE TABLE cleanup_runs (
    id          INTEGER PRIMARY KEY,
    tool        TEXT NOT NULL,     -- unused_images, trash, revisions, recompress, orphans, vacuum
    status      TEXT NOT NULL CHECK (status IN ('running', 'done', 'failed', 'interrupted')),
    items       TEXT NOT NULL,     -- JSON array of the IDs/paths confirmed
    total       INTEGER NOT NULL,
    done        INTEGER NOT NULL DEFAULT 0,
    skipped     INTEGER NOT NULL DEFAULT 0,
    freed_bytes INTEGER NOT NULL DEFAULT 0,
    error       TEXT,
    started_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    started_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    finished_at TEXT
) STRICT;
CREATE UNIQUE INDEX cleanup_runs_one_running ON cleanup_runs (status) WHERE status = 'running';

ALTER TABLE media ADD COLUMN recompressed_at TEXT;

-- 0012_backups.sql: backup runs, the remote objects this blog wrote, and the
-- content change counter that lets a scheduled run skip when nothing changed.
-- One row per backup attempt, kept 90 days (the hourly maintenance job).
CREATE TABLE backup_runs (
    id            INTEGER PRIMARY KEY,
    kind          TEXT NOT NULL CHECK (kind IN ('scheduled', 'manual', 'restore_check', 'export')),
    status        TEXT NOT NULL CHECK (status IN ('running', 'success', 'skipped', 'failed', 'interrupted')),
    destination   TEXT NOT NULL,             -- drive | s3 | download
    stamp         TEXT,                       -- the backup's stamp (success, restore_check: the one checked)
    db_bytes      INTEGER NOT NULL DEFAULT 0, -- snapshot size sent
    files_new     INTEGER NOT NULL DEFAULT 0,
    files_dropped INTEGER NOT NULL DEFAULT 0, -- changed or gone while read; sent next time
    bytes_sent    INTEGER NOT NULL DEFAULT 0,
    removed       INTEGER NOT NULL DEFAULT 0, -- backups deleted by retention
    freed_bytes   INTEGER NOT NULL DEFAULT 0,
    error         TEXT,                       -- stable code or text, no secrets
    started_by    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    started_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    finished_at   TEXT
) STRICT;
CREATE UNIQUE INDEX backup_runs_one_running ON backup_runs (status) WHERE status = 'running';
CREATE INDEX backup_runs_started ON backup_runs (started_at DESC, id DESC);

-- Remote objects this blog wrote and has not deleted.
CREATE TABLE backup_objects (
    id          INTEGER PRIMARY KEY,
    destination TEXT NOT NULL,
    chain       TEXT NOT NULL,     -- destination + place + key_id + chain start stamp
    kind        TEXT NOT NULL CHECK (kind IN ('snapshot', 'manifest', 'pack')),
    name        TEXT NOT NULL,     -- relative name, e.g. packs/…-1.zip.age
    remote_id   TEXT,              -- Drive file id; NULL for S3
    stamp       TEXT NOT NULL,
    size        INTEGER NOT NULL,
    sha256      TEXT NOT NULL,
    unreadable  INTEGER NOT NULL DEFAULT 0,  -- manifest whose content is unknown (other key), see retention
    UNIQUE (destination, name)
) STRICT;

-- Packs each kept backup needs (manifest object → pack object).
CREATE TABLE backup_manifest_packs (
    manifest_id INTEGER NOT NULL REFERENCES backup_objects(id) ON DELETE CASCADE,
    pack_id     INTEGER NOT NULL REFERENCES backup_objects(id),
    PRIMARY KEY (manifest_id, pack_id)
) STRICT;

-- Files already sent in the current chain.
CREATE TABLE backup_files (
    path     TEXT PRIMARY KEY,     -- relative to DATA_DIR
    size     INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    pack_id  INTEGER NOT NULL REFERENCES backup_objects(id)
) STRICT;

-- Content change counter for "skip when nothing changed".
CREATE TABLE content_version (id INTEGER PRIMARY KEY CHECK (id = 1), seq INTEGER NOT NULL);
INSERT INTO content_version VALUES (1, 0);

-- Every write to a content table bumps the counter. Not counted: sessions,
-- audit_log, notifications, notification_deliveries, cleanup_runs, backup_*.
-- Then one AFTER INSERT, UPDATE and DELETE trigger per content table bumps content_version.seq (see below).

-- 0014_users_invites.sql: last sign-in, invite and reset links, per-person notices.
ALTER TABLE users ADD COLUMN last_login_at TEXT;           -- set by sign_in
CREATE TABLE account_links (
    id           INTEGER PRIMARY KEY,
    kind         TEXT NOT NULL CHECK (kind IN ('invite', 'reset')),
    token_hash   TEXT NOT NULL UNIQUE,                     -- SHA-256 hex
    user_id      INTEGER REFERENCES users(id) ON DELETE CASCADE, -- reset: the account; invite: set when used
    display_name TEXT,                                     -- invite only
    role         TEXT CHECK (role IN ('admin', 'editor', 'author')), -- invite only
    created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    expires_at   TEXT NOT NULL,
    used_at      TEXT,
    revoked_at   TEXT
) STRICT;
ALTER TABLE notifications ADD COLUMN user_id INTEGER REFERENCES users(id) ON DELETE CASCADE;
-- users_content_update is recreated as AFTER UPDATE OF every users column except last_login_at.

-- 0015_google_sign_in.sql: Google sign-in and email-bound invites.
CREATE TABLE user_identities (
    id            INTEGER PRIMARY KEY,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider      TEXT NOT NULL CHECK (provider IN ('google')),
    subject       TEXT NOT NULL,                 -- the OIDC `sub`
    email         TEXT NOT NULL,                 -- last seen, a label only
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_login_at TEXT,
    UNIQUE (provider, subject),
    UNIQUE (user_id, provider)
) STRICT;
ALTER TABLE account_links ADD COLUMN email TEXT;  -- invites from M17 on
-- Triggers count an insert, a delete and a change of any column except last_login_at as content.

-- 0016_posts_cover_index.sql: posts looked up by cover image.
CREATE INDEX posts_cover ON posts (cover_media_id) WHERE cover_media_id IS NOT NULL;

-- 0018_about_page.sql: the About page is a posts row with placement 'about'.
-- 'about_old' is a page replaced by one of the other kind (always trashed).
ALTER TABLE posts ADD COLUMN placement TEXT NOT NULL DEFAULT 'post'
    CHECK (placement IN ('post', 'about', 'about_old'));
CREATE UNIQUE INDEX posts_one_about ON posts (placement) WHERE placement = 'about';

CREATE TABLE about_page (
    id                 INTEGER PRIMARY KEY CHECK (id = 1),   -- one row
    content_changed_at TEXT,      -- set by triggers, see below
    source_name        TEXT,      -- file name of the last upload ...
    source_content_id  INTEGER,   -- ... and the revision or version it made
    pdf_sha256         TEXT,      -- the PDF: these five are all set or all NULL
    pdf_name           TEXT,
    pdf_size           INTEGER,
    pdf_uploaded_at    TEXT,
    pdf_checked_at     TEXT
    -- 0019_about_pdf_label.sql adds: pdf_label TEXT (the download button's
    -- text, at most 40 characters; NULL for the theme's own)
) STRICT;

-- 0020_page_views.sql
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

-- 0021_portfolio_page.sql: the portfolio, a second special post. The CHECK of
-- posts.placement becomes ('post', 'about', 'about_old', 'portfolio',
-- 'portfolio_old'), with one more index like posts_one_about, and the PDF
-- columns of about_page move here.
CREATE UNIQUE INDEX posts_one_portfolio ON posts (placement) WHERE placement = 'portfolio';

CREATE TABLE portfolio_page (
    id                 INTEGER PRIMARY KEY CHECK (id = 1),   -- one row
    content_changed_at TEXT,      -- set by triggers, as in about_page
    source_name        TEXT,
    source_content_id  INTEGER,
    pdf_sha256         TEXT,      -- the PDF: these five are all set or all NULL
    pdf_name           TEXT,
    pdf_size           INTEGER,
    pdf_uploaded_at    TEXT,
    pdf_checked_at     TEXT,
    pdf_label          TEXT,      -- the button's text; NULL for the default
    pdf_from_about     INTEGER NOT NULL DEFAULT 0,   -- moved here by 0021
    link_to_blog       INTEGER NOT NULL DEFAULT 1,   -- the page links to the blog
    in_blog_menu       INTEGER NOT NULL DEFAULT 1,   -- the blog's menu has the page
    host               TEXT       -- its own domain; NULL: /portfolio of the blog
) STRICT;
```

`user_identities` rows are content for backups (a restored blog keeps its links); a sign-in only sets `last_login_at` (and rewrites `email` with the same value when unchanged), which does not mark the database changed. The `sub` is what identifies a person; `email` is only a label and no sign-in or invite ever matches on it. An invite's `email` is trimmed and lower-cased; invites made before 0015 have none and cannot be accepted or renewed. `display_name` stays for old rows; new invites leave it NULL.

`notifications` (0011) are shown in the admin; their text is rendered at view time from `kind` + `params` in the reader's language (emails and Telegram messages use the site language). `severity` is `info`, `warning` or `critical`. `notification_deliveries` is the outbox for email and Telegram: one row per channel, `pending` until `sent` or `failed`, retried at `next_try_at`; `last_error` never holds a password or a token. `cleanup_runs` records each run of a storage cleanup tool (`items` is the JSON array of the IDs or paths confirmed); the partial unique index `cleanup_runs_one_running` allows one `running` row app-wide. `media.recompressed_at` (0011) is set when the recompress tool rewrote the file.

The storage monitor (`jobs::storage`, 30 s after start and then every 10 minutes; the parts and orphans come from an hourly folder walk) stores its last measurement in the `storage_snapshot` setting: JSON `{disk: {total, free, used}, level, parts: {images, html, trash, revisions, database, other}, measured_at}` (bytes; `level` is `ok`, `warning`, `critical` or `blocked`; `parts` is `null` when only the disk was read). It is loaded into memory at start, so the admin shows the last reading before the first run.

HTML post version rows are never updated; a rollback only changes `posts.current_html_version_id`. `word_count` and `excerpt` are computed once from the first 100 000 characters of the entry page's text (outside `script`, `style`, `noscript`, `template` and `title`), so lists and feeds never read the files. Purging the post deletes its rows (cascade) and then its `pages/<post_id>/` folder.

`media` rows are inserted by an import's confirm and by an upload from the images library or the editor (`INSERT … ON CONFLICT(sha256) DO NOTHING`, so the same bytes again reuse the row and keep its first `original_name`). The library writes `alt` (trimmed, at most 300 characters) and deletes a row only when nothing uses it: no `post_media` row (any revision, trashed posts included) and no `posts.cover_media_id`; the original and its variant files go after the commit. There is no media trash and no `deleted_at` on `media` ([decision 68](decisions.md)). `sha256` is the hash of the **uploaded** bytes (the dedup key and the file name); the file on disk is the cleaned copy (metadata removed), and `size_bytes` its size. `width` and `height` are the displayed size: swapped for a JPEG whose Exif orientation is 5 to 8. New rows are stored with `clean = 1`; rows from before 0010 read `clean = 0`. The media job (`jobs::media_variants`, one task, woken after every store and at start-up) takes the oldest row with `variants IS NULL` or `clean = 0` and fewer than 3 `variant_attempts`, counts the attempt first (so a crash counts), cleans a `clean = 0` file in place (temporary file renamed over it; then `clean = 1` and the displayed size and new size are stored; a file that cannot be parsed is left as it is) and writes the WebP variants `aa/<sha256>-<w>.webp` (`w` in 640, 1280, 1920, only those below the displayed width). `variants` is then a JSON array `[{"w":640,"h":427,"bytes":31200}, …]` ascending by `w`, or `[]` with `variant_error` `animated`, `too_many_pixels`, `decode` or `small` (640 px wide or less). A row still unfinished after 3 attempts is closed: `variants` becomes `[]` if still NULL and `variant_error` `failed`, or `clean` when the file's metadata could not be removed (the file is then served as it was; its displayed size is still read and stored), but `failed` when the file was missing at the last attempt. Only originals (`aa/<sha256>.<ext>`) count as media URLs in post content; variant URLs are served but never referenced. `posts.cover_media_id` (0010) is the post's cover image (text posts; set from the editor's settings or the library's choose page): setting it also adds a `post_media` row, so a cover counts as a use, and a purge sets it to NULL before releasing the post's images (`ON DELETE RESTRICT`). `post_media` rows are added on every create, save, autosave and revision restore of a text post for each `/media/…` URL in its JSON (image `src` and link `href`; unknown paths are ignored) and never removed while the post exists. A purge deletes the post's `post_media` rows, then every `media` row that no other `post_media` row uses (`RESTRICT` keeps a used row from going by accident), all in the purge transaction; the files (original and variants) go after the commit, each only if no `media` row names its path again by then (checked and removed under the write connection). Imported text posts record `post_revisions.import_source` as `<upload name>:<entry file>`; a revision uploaded for the About page records the upload name alone.

Page views (0020) are sums per day, written once a minute from memory (`jobs::views`) and at shutdown; nothing about a single visitor is stored. `day` is the date in the site time zone at that moment and is not changed when the time zone is. `site_views` counts every page, the About page and lists included; `post_views` goes with a purged post, the blog's total stays. A day holds at most 200 named hosts in `referrer_views`, the rest is added to host `''`; the daily maintenance pass deletes referrers older than 400 days, the other two tables are kept. A scheduled backup carries these tables but is never started by them, so restoring can lose the views since the last backup.

Administrators read it at `/admin/audit` ([api](api.md)); the page joins `post:<id>`, `media:<id>` and account targets to their current names. The audit log is kept six months (183 days); `auth.login_failed` rows, one per wrong password and most of the table, 90 days (the daily maintenance pass removes older rows).

Audit actions (their texts are in `src/web/admin/audit_text.rs`): `backup.export`, `setup.completed`, `auth.login_succeeded`, `auth.login_failed` (detail `reason`: `unknown_user`, `wrong_password` or `disabled`; a Google sign-in has `method: google` and `reason` `unlinked` or `disabled`; a Google invite or link refused after Google answered has `method: google`, `purpose` `invite` or `link` and `reason` `google_wrong_account`, `google_taken` or `invite_old` (invite, no user id) or `google_taken` or `google_already_linked` (link, the signed-in user's id); never an email), `auth.logout`, `account.password_changed`, `account.password_change_failed`, `account.sessions_revoked`, `account.preferences_changed`, `account.username_changed`, `account.username_change_failed`, `account.export_password_failed`, `user.google_link_password_failed`, `user.google_unlink_password_failed`, `cli.admin_created`, `cli.password_reset`, `settings.logo`, `settings.icon` and `settings.cover` (detail `action`: `set` with name, size and dimensions, or `remove`; the cover also `position` with `position`), `settings.site_changed`, `settings.fonts`, `settings.alerts`, `settings.backup`, `settings.system`, `site.reset`. Themes: `theme.install`, `theme.activate`, `theme.delete`, `theme.options`. Storage, backup and alerts: `storage.<tool>` (one per cleanup run, the tool as in `cleanup_runs.tool`), `backup.run`, `backup.drive_connected`, `backup.drive_disconnected`, `alerts.test`. Any post (target `post:<id>`): `post.published`, `post.unpublished`, `post.scheduled`, `post.unscheduled`, `post.scheduled_published` (by the scheduler), `post.trashed`, `post.restored`, `post.revision_restored`. HTML posts (target `post:<id>`): `post.created` (`{kind: "html", version, sha256}`), `post.html_version_added` (`{version, sha256}`), `post.html_rolled_back` (`{version, previous}`), `post.display_mode_changed` (`{mode}`) and `post.meta_saved` (`{slug}`); `post.purged` also names the `kind` and counts `media_removed`. Imports (target `post:<id>`): `post.created` with `{kind: "text"|"html", import: {name, entry, sha256, images_stored, images_missing, images_external}}` (an HTML import keeps M8's `version` and `sha256` too); `images_stored` counts distinct files. The About page (target `post:<id>`): `about.created` (`{how: "blank"|"upload"}`), `about.replaced` (`{old_post_id, new_post_id}`, target the new page), `about.deleted` (rows from before 0021: `{pdf_removed}`, from "Delete page": the page went to the trash as `about_old`), `portfolio.pdf_label` (`{label}`, null for the theme's own; target `portfolio_page`), `about.published`, `about.unpublished`, `portfolio.pdf_uploaded` (`{name, size}`), `portfolio.pdf_removed` and `portfolio.pdf_confirmed` (these three: target `portfolio_page`); an upload onto a page of the same kind is `post.revision_added` (`{kind, import}`) or `post.html_version_added` (with `kind` and `import` too). Images (target `media:<id>`): `media.upload` (`{name, sha256, bytes, existing}`, `existing` when the same bytes were already stored), `media.alt` (`{alt}`), `media.recompress` and `media.delete` (`{path, files_removed}`). A text post's cover change is `post.meta_saved` with `{cover_media_id}` (target `post:<id>`). Accounts (target: the link id for invites, the account id otherwise; each written in the transaction of the change): `user.invited` (`{role}`), `user.invite_renewed` (`{replaces}`), `user.invite_revoked`, `user.joined` (by the new account, `{role, invited_by, method: google}`), `user.google_linked` (`{}`), `user.google_unlinked` (`{}`, or `{by_admin: true}` when an administrator did it), `user.role_changed` (`{from, to}`, plus `links_revoked` when an administrator is demoted), `user.disabled` (`{links_revoked}`), `user.enabled`, `user.sessions_revoked` (`{count}`), `user.reset_link_created` (`{link}`), `account.password_reset` (by the account, `{sessions_ended}`); `user.invite_email_sent` and `user.reset_email_sent` (target the link) are written after the email went. No email address is stored in the audit log. Analysing, adding images and cancelling an import are not audited (nothing durable changes); import sessions live on disk, not in the database ([decision 51](decisions.md)). Details never hold passwords or tokens. The portfolio also has `portfolio.created`, `portfolio.replaced`, `portfolio.deleted`, `portfolio.published` and `portfolio.unpublished` (as for the About page), `portfolio.links_changed` and `portfolio.host` (`{host}`, null for none; both target `portfolio_page`). Rows written before 0021 name the PDF's actions `about.pdf_*`.

Backups (0012 and 0013; [decisions](decisions.md) 79 to 93):

- `backup_runs`: one row per attempt, `kind` `scheduled`, `manual`, `restore_check` or `export` (a download, `destination` `download`; 0013 rebuilt the table to widen the CHECK, nothing else changed), kept 90 days by the hourly maintenance job. A single `running` row at a time (partial unique index); at start-up a `running` row becomes `interrupted`. `files_dropped` counts the files that changed or vanished while a run read them, shown in the history details. A backup sends them on its next run; an export's copy simply lacks them, and its history line says so. `error` is a stable code (`drive_unauthorized`, `drive_quota`, `s3_denied`, `s3_not_found`, `network`, `disk_full`, `passphrase`, `pack_missing`, `integrity`, `remote`, ...) or short text with secrets removed.
- `backup_objects`: the remote objects this blog wrote and has not deleted (`snapshot`, `manifest`, `pack`), named relative to the backup root (`packs/<stamp>-<n>.zip.age`); `remote_id` is the Drive file id (NULL for S3). `chain` is `<destination>:<place>:<key_id>:<stamp the chain started>`, where `<place>` is the first 12 hex digits of a SHA-256 of where the backups go (the Drive folder id; the S3 endpoint, bucket and prefix). A new place starts a new chain, and the successful run that starts it forgets the rows of earlier places (the objects stay there, untouched), so the size, the count of backups kept and retention only see the current place. `unreadable = 1` marks a manifest whose content is unknown because it was made with another passphrase (retention keeps the packs it might need).
- `backup_manifest_packs`: the packs each kept backup needs; retention deletes a pack only when no kept manifest references it.
- `backup_files`: the files already sent in the current chain (`path` relative to `DATA_DIR`, `size`, `mtime_ns`, the pack that holds it). A file is sent again when its size or mtime differs; the table is emptied when the chain changes and rebuilt by `fpost restore`.
- `content_version` holds one counter. Insert, update and delete triggers bump it on `users`, `posts`, `post_revisions`, `tags`, `post_tags`, `site_images`, `themes`, `html_page_versions`, `media`, `post_media`, `about_page`, `user_identities` (an update only when a column other than `last_login_at` changes value) and `settings`, except the `settings` keys `storage_snapshot`, `alert_disk_*`, `update_*` and `backup_*`. `sessions`, `account_links`, `audit_log`, `notifications`, `notification_deliveries`, `cleanup_runs`, `site_views`, `post_views`, `referrer_views` and the `backup_*` tables are not counted. Updates of `users` count only when a column other than `last_login_at` changes (0014 recreated `users_content_update` as `AFTER UPDATE OF ...`), so signing in does not trigger a backup. A scheduled backup is skipped when the counter equals `backup_last_seq` and the chain key is unchanged. The storage cleanup runner bumps it itself, because deleting orphan files changes no row. A new setting that the app rewrites on its own must be added to the exclusion list in a new migration.
- Settings keys: `backup_destination` (`drive` or `s3`; empty means none chosen), `backup_every_hours` (1, 6, 12, 24; default 6), `backup_start` (`HH:MM` in the site time zone; default 03:00), `backup_keep` (7, 14, 30, 60, 90; default 14), and the state the app keeps: `backup_last_seq`, `backup_chain`, `backup_key_id`, `backup_last_success_at`, `backup_last_good_at` (success or skip), `backup_last_scheduled_at`, `backup_last_check_at`, `backup_last_check_ok`, `backup_stale_notified`, `backup_configured_at`, `backup_unset_notified`.
- The Google Drive refresh token is not in the database: it is in `DATA_DIR/secrets/drive.json`.
- The snapshot that is uploaded has `sessions` and `notification_deliveries` emptied (with `secure_delete` on), so a restored blog signs everyone out and holds no delivery errors.

`_sqlx_migrations` is managed by sqlx.

## 5. Table overview

Every table is implemented; "impl. in" names the migration that made or changed it.

```
users ─┬──< user_identities          (Google sign-in)
       ├──< sessions
       ├──< posts >─┬──< post_revisions        (text posts)
       │            ├──< html_page_versions    (HTML posts)
       │            ├──< post_tags >── tags
       │            └──< post_media >── media
       └──< audit_log
settings · notifications · posts_fts (FTS5)
```

| Table | Key columns | Notes |
|-------|-------------|-------|
| `users` (impl. in 0002, 0014) | see §4; 0014 adds `last_login_at` (set at sign-in) | `password_hash` NULL = no password (not created by the invite flow, which requires one) |
| `user_identities` (impl. in 0015) | `user_id`, `provider` (`google`), `subject`, `email`, `created_at`, `last_login_at`; UNIQUE(`provider`,`subject`) and UNIQUE(`user_id`,`provider`) | `subject` is the stable OIDC `sub`; one Google account per person; cascade on user delete |
| `sessions` (impl. in 0002) | see §4 | host-only cookie on the admin host |
| `posts` (impl. in 0003) | `kind` (`text`/`html`), `slug` UNIQUE, `title`, `summary`, `status` (`draft`/`scheduled`/`published`), `published_at`, `author_id`, `cover_media_id`, `display_mode` (`embedded`/`fullscreen`), `current_revision_id`, `current_html_version_id`, `deleted_at`, `placement` (`post`/`about`/`about_old`, 0018; `portfolio`/`portfolio_old`, 0021) | partial index on `(status, published_at DESC) WHERE deleted_at IS NULL`. `id` is `AUTOINCREMENT` so a purged post's ID is never reused (audit rows name posts by ID). `slug` is NULL while a draft has no title. The About page (`placement = 'about'`, at most one, enforced by `posts_one_about`) has no slug and is left out of every post list, count, feed, sitemap `/posts` entry, neighbour link and search; a replaced one (`about_old`) is in the trash and visible only to those who may manage the blog. The portfolio (`portfolio`, `portfolio_old`, `posts_one_portfolio`) follows the same rules. `cover_media_id` (v0.3) is added by 0010; `display_mode` (default `embedded`) and `current_html_version_id` (HTML posts, no foreign key, kept by services) by 0008. `current_revision_id` has no foreign key (circular); services keep it. `published_at`: now on first publish, the chosen time on schedule, kept on unpublish (a republish keeps the original date), NULL on unschedule, unchanged by edits |
| `post_revisions` (impl. in 0003, 0004) | `post_id`, `title`, `content_json`, `body_html`, `body_text`, `fonts_used` (JSON), `word_count`, `outline_json`, `is_autosave`, `import_source`, `author_id` | `content_json` is the source of truth; `body_html`/`body_text` are derived on save. `fonts_used` is a JSON array of font names. `word_count` (reading time) and `outline_json` (JSON array of `{level, id, text}` for the h2/h3 headings, whose `id`s are the `h-*` anchors in `body_html`) are computed on save (migration 0004 backfills `word_count` approximately from `body_text`). At most one `is_autosave = 1` row per post (unique partial index), overwritten in place and deleted by the next manual save |
| `html_page_versions` (impl. in 0008) | see §4 | files under `DATA_DIR/pages/<post_id>/v<version>/`, derived from the row (no stored path); immutable rows, no soft delete: they go with the post on purge |
| `media` (impl. in 0009, 0010) | see §4; 0010 adds `variants` (JSON), `variant_error`, `variant_attempts`, `clean` and the indexes `media_created`, `media_pending` | `sha256` (of the uploaded bytes) deduplicates uploads; `path` is `aa/<sha256>.<ext>` under `DATA_DIR/media`, variants `aa/<sha256>-<w>.webp`; `kind` is `image` only for now; `alt` stays empty until the library edits it |
| `tags`, `post_tags` (impl. in 0003) | `slug` UNIQUE, `name` | an existing tag keeps the spelling it was created with; unused tags are kept |
| `about_page` (impl. in 0018) | one row (`id = 1`): `content_changed_at`, `source_name`, `source_content_id` | the About page's own data (its PDF moved to `portfolio_page` in 0021). `about_content_changed` sets `content_changed_at` when `current_revision_id` or `current_html_version_id` of the post with `placement = 'about'` changes, and `about_placed_insert` / `about_placed_update` when a post becomes the About page, so no save path can forget it. A change of display mode or title does not move it |
| `portfolio_page` (impl. in 0021) | one row (`id = 1`): `content_changed_at`, `source_name`, `source_content_id`, `pdf_sha256`, `pdf_name`, `pdf_size`, `pdf_uploaded_at`, `pdf_checked_at`, `pdf_label`, `pdf_from_about`, `link_to_blog`, `in_blog_menu`, `host` | the portfolio's own data, with triggers like those of `about_page`; the five PDF columns are all set or all NULL. `pdf_label` is kept apart from them, so it outlives a removed PDF, and "Delete page" clears it. `host` is a lower-case ASCII domain and is ignored when the configuration names the same host |
| `post_media` (impl. in 0009) | (`post_id`, `media_id`), index `(media_id, post_id)` | added on create, save, autosave and restore, never removed while the post exists; purge removes media no other post uses; the images library's "In use" filter and delete check read it; drives the storage cleanup tool's "unused images" (M13) |
| `themes` (impl. in 0007) | `name`, `version` (UNIQUE together), `size_bytes`, `file_count`, `sha256` (of the zip), `installed_at`, `installed_by` | one row per uploaded version, files under `DATA_DIR/themes/<name>/<version>/`; the built-in `default` theme has no row; rows are never edited, only deleted (not the active one) |
| `settings` (impl.) | key/value JSON | `site_title`, `site_description`, `site_language` (`en`/`vi`), `site_timezone` (IANA name, default `UTC`), `active_theme` (`default` or `name@version`; unset means `default`), `theme_store_sequence` (highest `sequence` of a theme store index seen; kept by a reset), `font_heading`, `font_body` (a catalog family name; unset means the theme's own font), `font_scale` (`small` 0.9375, `large` 1.125; unset means `normal`; fonts have no table, their catalog is embedded in the binary), `site_cover_position` (`top`, `center` or `bottom`; unset means `center`), `theme_options.<name>` (saved options of a theme name, shared by its versions), `storage_snapshot` (JSON, see §4), `alert_disk_level`, `alert_disk_sent_at` and `alert_disk_external` (the last disk level notified, when, and whether that notice went to email or Telegram: `"1"`/`"0"`), `alert_email_enabled`, `alert_email_to`, `alert_telegram_enabled`, `alert_telegram_chat`, `alert_telegram_thread` (where alerts go), `update_check`, `update_latest` (JSON `{version, url, checked_at, error}`), `update_notified` (the last version the administrators were told about), `backup_*` (destination, schedule, retention and the backup state, see §4). Google sign-in has no key here: it is set up only by environment variables |
| `notifications` (impl. in 0011, 0014) | see §4; 0014 adds `user_id` (NULL: for administrators; set: for that person, deleted with the account) | `notification_deliveries` holds the email/Telegram sends |
| `account_links` (impl. in 0014, 0015) | `kind` (`invite`/`reset`), `token_hash` UNIQUE (SHA-256 hex, never the token), `user_id` (reset: the account; invite: set when used), `email` (invite only, from 0015: the Google address that may accept it), `display_name` (old invites only) and `role` (invite only), `created_by`, `created_at`, `expires_at`, `used_at`, `revoked_at` | invite valid 48 hours, reset 1 hour; used, revoked or expired rows older than 90 days are deleted by the hourly maintenance job |
| `cleanup_runs` (impl. in 0011) | see §4 | one `running` row at a time |
| `audit_log` (impl. in 0002) | `user_id`, `action`, `target`, `detail` (JSON) | every state-changing admin action |
| `posts_fts` (impl. in 0003) | FTS5 over title, summary, body; `tokenize='unicode61 remove_diacritics 2'` | accent-insensitive search (Vietnamese included); `rowid` = `posts.id`; indexes every post, public search joins `posts` to filter. `đ`/`Đ` are folded to `d` before indexing and matching, because `remove_diacritics` does not fold them |

## 6. Backups and restore

- Before migrations: an automatic `VACUUM INTO` copy in `$DATA_DIR/backups/` (implemented).
- Off-site: the app's own backup job sends a snapshot of the database (`VACUUM INTO`, gzip, optional age encryption) and the changed files to Google Drive or an S3-compatible bucket ([system design §8](system-design.md#8-storage-backup-and-alerts)). The tables are in §4 (0012).
- Restore: `fpost restore` on the new machine, before `serve` ([API & CLI §7](api.md#7-cli)). It writes the database to `DATABASE_PATH` after `PRAGMA integrity_check` passes, then rebuilds `backup_objects`, `backup_manifest_packs`, `backup_files` and `backup_chain` from the remote listing and manifests. `sessions` is empty after a restore.
- Restore check: every 7 days the job downloads the newest backup's snapshot, runs `PRAGMA integrity_check`, counts posts and confirms every pack the manifest names is at the destination; `fpost restore --check` does the same by hand and also verifies every pack's SHA-256.
- Download: `/admin/export` streams a full copy as a zip without touching `backup_objects`, `backup_manifest_packs`, `backup_files` or the chain; `fpost restore --file` restores from it and then forgets the chain.
- Manual: `sqlite3 featherpost.db ".backup backup.db"`. Never copy the live `.db` file while the app is writing.
