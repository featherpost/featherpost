# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Server skeleton: axum on tokio, graceful shutdown, structured logging.
- Host-aware routing for the `split`, `single` and `local` deployment modes; unknown hosts get `421`.
- SQLite with WAL, separate read/write pools, migrations, automatic backup before migrating an existing database.
- `/healthz` endpoint and `featherpost healthcheck` command.
- Multi-stage Dockerfile (distroless, non-root), Docker Compose files and Caddyfiles for `split` and `single`.
- CI (fmt, clippy, tests, cargo-deny, Docker smoke test) and multi-arch image release workflow.
- Admin layout shell: desktop sidebar, mobile tab bar and "More" page, light and dark styles that follow the system.
- Admin UI in English and Vietnamese, chosen from the browser language.
- Self-hosted admin fonts (Be Vietnam Pro) and CSS, served with cache-busting URLs.
- Typed errors: internal details are logged, never shown; settings repository and service layer.
- First-run setup at `/admin/setup` with a one-time token printed in the log.
- Password sign-in and sign-out; passwords hashed with argon2id, at least 12 characters, common passwords refused.
- Sign-in rate limiting per client IP and per email: after 5 failures, locks of 1 to 15 minutes.
- Sessions stored as SHA-256 hashes with a 7-day idle and 30-day absolute lifetime; `__Host-` cookies in `split` and `single` mode.
- CSRF tokens and a same-origin check on every state-changing admin request; admin pages sent with `Cache-Control: no-store`.
- Settings: change password (signs out other devices), sign out all other devices, admin language and colour mode per account.
- Audit log of setup, sign-in, sign-out and account changes.
- `featherpost create-admin` command to create the administrator or reset its password; it refuses to create a second administrator.
- Post core (no editor yet): posts, revisions, tags and an FTS5 search index.
- Rich text rendered on the server from TipTap JSON through an allow-list of nodes, marks and attributes, then sanitised again with ammonia; YouTube and Vimeo embeds from a video ID only.
- Drafts with autosave (one autosave per post that never changes published content), a revision history and restoring an older revision.
- Publishing, scheduling, unpublishing, trash, restore and purge; every change is audited, and nothing is deleted automatically.
- Slugs from titles with Vietnamese accents removed (`Đường về nhà` → `duong-ve-nha`), unique with `-2`, `-3` suffixes.
- Accent-insensitive search that ignores query syntax typed by readers.

### Changed
- `SESSION_SECRET` (or `SESSION_SECRET_FILE`) of at least 32 bytes is now required in `split` and `single` mode.
- The admin `Content-Security-Policy` and `X-Robots-Tag` headers now apply in `single` and `local` mode too.

### Fixed
- Caddyfiles: raise the admin request body limit from 60 MB to 110 MB so zip uploads up to the default 100 MB limit are not rejected by the proxy.
