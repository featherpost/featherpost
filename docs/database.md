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
- Applied automatically at startup and by `featherpost migrate`.
- **Released migrations are never edited.** Fix mistakes with a new migration.
- Migrations only move forward; there are no down migrations. Instead, before applying pending migrations to an existing database, the app writes a consistent copy with `VACUUM INTO` to `$DATA_DIR/backups/pre-migrate-<applied>-to-<known>-<unix-time>.db`.
- CI (planned) runs an upgrade test: databases created by older releases are migrated to the current version.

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
```

`_sqlx_migrations` is managed by sqlx.

## 5. Planned schema

Added milestone by milestone; final column lists may change in review.

```
users ─┬──< user_identities          (Google sign-in)
       ├──< sessions
       ├──< posts >─┬──< post_revisions        (text posts)
       │            ├──< html_page_versions    (HTML posts)
       │            ├──< post_tags >── tags
       │            └──< post_media >── media
       └──< audit_log
settings · fonts · notifications · posts_fts (FTS5)
```

| Table | Key columns | Notes |
|-------|-------------|-------|
| `users` | `email` UNIQUE, `display_name`, `password_hash` NULL, `role` (`admin`/`editor`/`author`), `disabled_at` | `password_hash` NULL = Google sign-in only |
| `user_identities` | `user_id`, `provider`, `subject`, `email`, `last_login_at`; UNIQUE(`provider`,`subject`) | `subject` is the stable OIDC `sub` |
| `sessions` | id, `user_id`, `expires_at`, data | host-only cookie on the admin host |
| `posts` | `kind` (`text`/`html`), `slug` UNIQUE, `title`, `summary`, `status` (`draft`/`scheduled`/`published`), `published_at`, `author_id`, `cover_media_id`, `display_mode` (`embedded`/`fullscreen`), `current_revision_id`, `current_html_version_id`, `deleted_at` | partial index on `(status, published_at DESC) WHERE deleted_at IS NULL` |
| `post_revisions` | `post_id`, `title`, `content_json`, `body_html`, `body_text`, `fonts_used` (JSON), `is_autosave`, `import_source`, `author_id` | `content_json` is the source of truth |
| `html_page_versions` | `post_id`, `version`, `dir_path`, `entry_file`, `file_count`, `size_bytes`, `sha256`, `deleted_at`; UNIQUE(`post_id`,`version`) | files under `pages/<post_id>/v<version>/` |
| `media` | `path` UNIQUE, `kind`, `original_name`, `mime`, `size_bytes`, `sha256` UNIQUE, `width`, `height`, `alt`, `variants` (JSON), `uploaded_by`, `deleted_at` | `sha256` deduplicates uploads |
| `tags`, `post_tags` | `slug` UNIQUE, `name` | |
| `post_media` | (`post_id`, `media_id`) | maintained on save; drives "unused media" cleanup |
| `fonts` | `family` UNIQUE, `category`, `files` (JSON), `license`, `vietnamese`, `builtin` | font registry |
| `settings` | key/value JSON | `active_theme`, `theme_options.<name>`, `storage.*`, `notify.*`, `auth.google.*` |
| `notifications` | `level`, `kind`, `message`, `read_at`, `sent_to` (JSON) | |
| `audit_log` | `user_id`, `action`, `target`, `detail` (JSON) | every state-changing admin action |
| `posts_fts` | FTS5 over title, summary, body; `tokenize='unicode61 remove_diacritics 2'` | accent-insensitive search (Vietnamese included) |

## 6. Backups and restore

- Before migrations: automatic `VACUUM INTO` copy (implemented).
- Continuous: Litestream replica to S3-compatible storage (planned, optional).
- Manual: `sqlite3 featherpost.db ".backup backup.db"`. Never copy the live `.db` file while the app is writing.
- Restore check (planned): `featherpost restore-check` downloads a replica, runs `PRAGMA integrity_check` and counts posts.
