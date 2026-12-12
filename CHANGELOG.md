# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Storage monitor: every 10 minutes the app reads the data disk and the size of images, HTML posts, trash, old revisions, the database and the rest. Levels: warning at 80 % used, critical at 90 %, blocked at 95 % or below 500 MB free. At blocked, uploads of images, HTML posts, imports and theme zips are refused before the file is read (the JSON API answers `507` with `disk_full`); text editing and logo and icon uploads keep working. The dashboard shows a storage card and the admin menu a level dot.
- Storage page (Storage in the admin menu): a usage bar by part and seven cleanup tools, each with a preview of what it frees and a confirmation: largest files, unused images (unused for 24 hours), empty trash, old revisions (all but the 10 newest of each post not in the trash), recompress large originals (at most 2560 px wide; the original is replaced and cannot be recovered), orphan files and compact the database. One run at a time, with a progress card; each run is audited once. A run stopped by a restart is shown as interrupted.
- Notification centre (the bell in the admin, `/admin/notifications`): unread count, mark one or all as read, 90 days kept. Text is shown in the reader's language.
- Disk alerts by email and Telegram: set `SMTP_URL`, `SMTP_FROM` and `TELEGRAM_BOT_TOKEN`, then switch each channel on in Settings › Alerts and give a recipient (up to 10 email addresses; a Telegram chat and optional thread), with a test send (once per 30 s). Alerts are sent from an outbox with retries after 1 min, 5 min, 30 min, 2 h and 6 h. A change to a higher level is sent at once; a change to a lower one waits up to 6 hours (the return to normal is sent at once); a climb to warning within 6 hours of a back-to-normal notice waits for the 6 hours. Migration `0011_storage_notifications.sql`.
- Optional update check (Settings › System, off by default): once a day the app asks GitHub for the latest release and raises one notice per new version.
- Off-site backups (Settings › Backup, migration 0012): the app copies the database (sessions and delivery records removed) and the files of `media/`, `pages/` and `themes/` to Google Drive (own OAuth client, `drive.file` scope) or an S3-compatible bucket (`BACKUP_S3_*`). Every 1, 6, 12 or 24 hours (default 6, from 03:00 in the blog's time zone), only new or changed files go out in packs, a scheduled run with no change is skipped, and the newest 7 to 90 backups are kept (default 14). With `BACKUP_PASSPHRASE` (at least 12 characters) everything is encrypted in the `age` format. A weekly restore check verifies the newest backup; failures, a failed check and more than 24 hours without a good backup raise alerts. "Back up now" and a 90-day history are on the Storage page.
- `fpost restore [--list] [--snapshot STAMP] [--check] [--force] [--from drive|s3]` restores a backup into an empty data folder on a new machine (`--force` moves existing data to `pre-restore-<stamp>/`); everything is downloaded and checked before anything is put in place, and `DATA_DIR/restore.lock` keeps it apart from a running server.
- Download a full copy: the "Download export (.zip)" button on the Storage page's Backup card (`/admin/export`, migration 0013) asks for the current password, audits `backup.export` and streams `featherpost-<stamp>.zip` with the backup layout, encrypted only when `BACKUP_PASSPHRASE` is set. It is not counted as a backup and leaves the backup chain alone; scheduled backups wait while it runs, and a download stalled for 5 minutes is cancelled. `fpost restore --file PATH` restores from it (with `--check` and `--force`) and forgets the backup chain, so the next backup is a full one.

- Themes page in the admin: upload a theme as a `.zip`, preview, activate, roll back to an older version and delete, without a restart. Several versions of a theme are kept side by side under `DATA_DIR/themes/`.
- Safe zip reading shared by uploads: size, entry, unpacked-size and compression-ratio limits, unsafe paths and links refused, one top folder stripped.
- Theme checks at upload: allowed files only, no JavaScript, no `<script>` or `on…=` in templates, name and version rules, and a render of every template with sample data in English and Vietnamese. Versions are immutable.
- Theme options: a theme declares `[[options]]` in `theme.toml` (colour, select, boolean, text); the admin shows a form and templates read `options.<key>`. Values are kept per theme name across versions.
- Theme preview: the whole public site renders in another theme for one browser only (cookie on the public host, 30 minutes, never cached, banner with an exit link).
- Optional `assets/screenshot.png` shown on a theme's card.
- Static HTML posts: upload a `.html` page (at most 10 MiB) or a `.zip` of a page with its CSS, JavaScript, images and fonts (at most 100 MiB, each HTML file in it at most 10 MiB) as a new draft; one upload runs at a time (a second one waits); files of other types are skipped and listed. Each upload is an immutable version; upload a new version or switch back to an older one at any time. Title, link, tags, description and display mode are edited on the post's own admin page; publishing, scheduling, trash and purge work as for text posts.
- HTML posts are shown inside the theme in a sandboxed frame that grows and shrinks with the page (no inner scroll bar), or full screen under a thin bar with the blog's name. They appear in lists, tags, search, the sitemap and the feed, with an excerpt and reading time taken from the page's text (its first 100 000 characters).
- HTML post files are served by the app from the pages host (`split`) or under `/p/` (`single`, `local`), each response with its isolation headers (a CSP sandbox in every mode). Pages and text files are served as UTF-8. Only the current version of a published post is public; previews use a signed 30-minute link.
- Theme contract v1 gains optional `post.kind` and `post.html` (`{ url, mode }`); for an HTML post `post.body_html` is the frame. The built-in theme shows an "Open full screen" link.
- Import (Posts › Import), in three steps. Upload a `.md` (at most 512 KiB) or `.html` file, several files, a whole folder (desktop) or a `.zip` (phones pick files or a `.zip`); folders and several files are zipped in the browser with fflate, keeping sub-folders, with progress and a row per file. A report then shows the kind, the entry file (changeable), counts of images matched, missing and external, one row per image reference, skipped files, front matter used and ignored, other Markdown files and removed links; missing images can be added by name. Confirm creates a draft and opens it. Works without JavaScript for one file. One import makes one post; unconfirmed imports are kept for 24 hours (at most 3 per user) and can be cancelled.
- Markdown becomes ordinary rich text: CommonMark with tables, strikethrough, task lists, footnotes, GitHub alerts (as callouts) and Obsidian wikilinks and `![[image]]` embeds; front matter (YAML or TOML) gives the title, slug, tags (at most 20; a tag over 50 characters is cut, with a warning), summary and a past `date` kept as the publish date. The title falls back to the leading heading, then to the upload's file name. Raw HTML is dropped except `<img>` and `<br>`. A missing image becomes a "Missing image" box in the draft. Remote images and links are never downloaded.
- HTML pages and bundles imported this way become HTML posts (same rules as an HTML post upload); a bundle without `index.html` can be imported once an entry page is chosen. The report lists missing local files and external resources the page loads.
- Media store: images of imported Markdown posts (PNG, JPEG, GIF, WebP, checked by their bytes; at most 20 MiB, 16 384 px a side, 100 megapixels, 500 per import; never SVG) are stored once per content under `DATA_DIR/media/` and served by the app at `/media/…` with long-lived caching, `nosniff` and a sandboxing Content-Security-Policy. An image is removed when the last post using it is purged. A crash between storing an image file and the commit of its import can leave a file that no post uses; it stays until the storage cleanup tool (unused images and orphan files) arrives. Migration `0009_media.sql`.
- `fpost theme check <dir|zip> [--json] [--strict]`: the admin upload's checks on a theme folder or zip, without configuration or a database (also from the Docker image), with `path:line` messages, a JSON report and exit codes 0 pass, 1 refused, 2 usage.
- The theme kit `fp-theme-kit`, a separate binary `fpost-theme` for theme authors: `new` (a theme from the starter), `dev` (a local preview with sample posts that reloads on change and shows errors in the browser), `check` (the same check and output as the server's) and `pack` (a deterministic `<name>-<version>.zip` the admin accepts). Install it with `cargo install --locked --path crates/fp-theme-kit`; it has its own version, changelog and `fp-theme-kit-vX.Y.Z` tags, and is not in the Docker image.
- A starter theme (`crates/fp-theme-kit/starter/`, MIT-0): every template commented, one option of each type, light and dark, no web fonts or script; CI checks it with `--strict` with both binaries.
- The theme author guide, `docs/theme-authoring.md`.
- Theme checks also render an "every block type" sample page, at upload and whenever an installed theme is loaded (startup, preview, activation): a theme that fails on any block the editor makes is refused at upload and cannot be activated or previewed, and an active theme already installed that fails on it falls back to the built-in theme at startup (the setting is kept and the Themes page warns).
- Images library (Images in the admin menu): every stored image in a grid, newest first, with All / In use / Unused filters and search by file name or description; upload one or more images by button or by dropping them on the page; a details panel (a bottom sheet on phones) with size, dimensions, the sizes made, the alt text (editable), the posts using it, its link to copy, and Delete. An image can be deleted only when no post uses it (any revision, trashed posts and covers included); there is no image trash. Works without JavaScript for upload, filters, search, alt text and delete.
- Images in the editor: the image button opens a dialog with the library (search, pick, upload) and a Link tab for outside images; images pasted or dropped into the text are uploaded one at a time, in order, and inserted with their library alt text. An empty post shows how to add images. Only image files are uploaded: when rich text from a web page or a word processor is pasted, its images are not uploaded.
- Cover image for text posts: choose, upload or remove it in the editor's post settings (or from the library without JavaScript). HTML posts can get a cover only from the Images library's choose page (the HTML post screen has no cover setting yet). The default theme shows it above the title and in the post list, and the page gets an `og:image` for link previews. Themes read `post.cover` and `PostItem.cover` (`url`, `width`, `height`, `alt`, `srcset`, `share_url`); the starter theme and the theme kit's samples show it.
- Smaller images for readers: each stored image gets WebP copies 640, 1280 and 1920 px wide (only those narrower than the original), made in the background one image at a time, so a large upload or import never slows down the site. Images in text posts are served with `width`, `height`, `srcset`, `sizes` and `decoding="async"`, also in posts written before this version. Feeds and HTML posts are unchanged. Migration `0010_media_library.sql`.
- Images API for the editor: `GET /api/v1/media` (search, pages), `POST /api/v1/media` (upload one image) and `PATCH /api/v1/media/{id}` (alt text).
- `scripts/bench-variants.sh`: a memory check that makes the sizes of a 40 megapixel JPEG (landscape, portrait or 9:16) or WebP, the largest RGBA PNG accepted, or a JPEG with a near-20 MiB upload at the same time, in the Docker image under a 256 MiB limit (at most 220 MiB measured); results in `docs/benchmarks.md`.

- Fonts: choose the blog's heading font, body font and text size (small, normal, large) in Blog › Fonts, with a live preview. Ten open-licence families are built into the app (Literata, Be Vietnam Pro, Lora, Noto Serif, Inter, Source Serif 4, Merriweather, Playfair Display, Montserrat, Nunito), served from your own domain with long-lived caching and without a third-party request; the release binary grows by about 1.1 MB net (the default theme no longer ships its own fonts). The choice is in the audit log as `settings.fonts`.
- Themes read the blog's fonts as `--font-heading`, `--font-body` and `--font-scale`; the server adds the font stylesheet before `</head>` of every themed page (theme checks warn when a template has no `</head>`). See `docs/themes.md` and `docs/theme-authoring.md`.
- Editor: the font menu lists the same fonts, and the writing area uses the blog's fonts and text size; a font picked for a selection still wins.

### Changed
- Purging a post now also removes an image that only it used as cover, and keeps an image another post uses as cover. The image library and the "unused images" tool share one "image is used" rule.
- A stored image can now be rewritten, only by the recompress tool; its hash and file name stay the same.
- The admin's "Theme" menu item is now "Blog", with the sections Blog info, Logo and icon, Theme and Fonts (`/admin/blog/{info|logo|theme|fonts}`). Settings keeps Account and Admin appearance (`/admin/settings/{account|appearance}`). Each shows one section at a time: a side list on wide screens, a list that opens a section page on phones and tablets. Old addresses (`/admin/themes`, `/admin/settings/site` and others) redirect.
- The built-in theme (1.1.0) no longer ships its own fonts; it uses the blog's.
- The posts list has two actions, as designed: "Import content" (Markdown or HTML: a file, a `.zip` or a whole folder) and "Write a post". The separate "New HTML post" button is gone; its upload form stays at `/admin/posts/html/new`.
- The server command is now `fpost` (it was `featherpost` on main before this change); scripts that run `featherpost …` must run `fpost …`. The theme kit command is `fpost-theme`.
- Theme assets (the built-in theme's included) are sent with `X-Content-Type-Options: nosniff` and a Content-Security-Policy that blocks scripts.
- A theme that fails to load at startup is logged and the built-in theme is served (the setting is kept, the Themes page warns); a page that fails with an uploaded theme is rendered by the built-in theme.
- The mobile "More" page describes Themes as "Upload, preview and switch themes".
- Caddy no longer serves the pages host or `/p/` from disk: both are proxied to the app (see `deploy/`). A self-managed proxy must forward them too.
- The rich-text editor, revisions and autosave refuse HTML posts (the editor link opens the HTML post's page).
- One heavy upload (theme, HTML post or version, import upload, adding images to an import, import confirm, import cancel) runs at a time across the whole app, and the slot stays taken until the work ends, even if the browser disconnects; an import confirm always runs to the end. `DATA_DIR/tmp` is created at startup.
- The hourly maintenance removes temporary `.tmp-*` folders left over by interrupted uploads once they are more than an hour old, and import sessions older than 24 hours.
- **Operators: copy the new `deploy/Caddyfile.split` (or `Caddyfile.single`) and `deploy/docker-compose.yml`.** Caddy no longer serves `/media/*` from disk and no longer mounts the data folder; everything, stored images included, is proxied to the app. A self-managed proxy (`docker-compose.no-proxy.yml`) must forward `/media/` to the app too.
- Theme uploads now stage under `themes/.tmp-*` so the maintenance sweep finds leftovers. Old `themes/<name>/.tmp-*` folders left by interrupted uploads of earlier builds are not swept; they can be deleted by hand.
- Purging a post also counts the stored images it removed (`media_removed` in the audit log); posts list the images they use in `post_media`.
- Development note: on a case-insensitive file system (macOS by default) a zip (theme, HTML post or import) holding both `A` and `a/b` can still fail with a server error rather than the clear refusal; Linux (Docker) is not affected.
- Development note: migration `0008_html_posts.sql` changed while this release was being built. A database created by an earlier build of this work fails the migration check; delete it (or the dev data directory) and start again. Released databases are not affected.
- The repository is a Cargo workspace: the server stays the root package, and the theme core moved into the library `crates/fp-theme`, shared with the theme kit `crates/fp-theme-kit`. Behaviour, admin messages and security headers are unchanged.
- A theme error about TOML syntax in `theme.toml` or a catalog names the line.
- The import report no longer warns about JPEGs that carry a GPS location: it lists them and says the location is removed when they are stored. The upload screen says Markdown images have their camera data removed (HTML post files are kept as they are).

### Fixed
- Activating a theme ends a theme preview started before it, so the browser that previewed another theme sees the theme just activated instead of the preview for up to 30 minutes.
- A zip holding both a file and a folder of the same path (`a` and `a/b`) is refused with a clear message instead of failing with a server error.
- A purge could remove an image file that an import was storing again at the same moment; the check and the removal now run under the database's write lock.

### Security
- Outbound connections are added for SMTP, Telegram and the optional GitHub release check, over rustls (ring) with no OpenSSL; the SMTP password and the bot token are kept out of logs, pages, the audit log and stored errors (the `ureq` log targets are capped at info). The binary grows by about 2 MB. See [security](docs/security.md#410-outbound-requests).
- The Mozilla root certificates used for those connections come from `webpki-roots`, under CDLA-Permissive-2.0 (a permissive licence for data), now allowed for that crate only ([decision 78](docs/decisions.md)).
- Image metadata is removed when an image is stored (library, editor and Markdown imports): EXIF with the GPS location, XMP, IPTC, comments and data hidden after the end of the picture (such as a phone's motion-photo video). The orientation is kept so pictures stay upright. Images stored by earlier versions are cleaned in the background after the upgrade; a file that cannot be read for cleaning is kept as it was and marked in the library.
- Image decoding has a budget: only one image is decoded at a time in the whole app, pictures over 40 megapixels (or a smaller one whose pixels would take more than 180 MiB, such as a 40 megapixel PNG with transparency; every 40 megapixel photo fits, landscape or portrait up to 9:16) get no smaller sizes, so making the sizes of a large photo stays inside a 256 MiB container. The 180 MiB can be changed with the new `MEDIA_DECODE_BUDGET_MIB` setting (64 to 4096; about 300 for a 512 MiB container); the 40 megapixel limit stays. An image upload (library, editor or import, including the import's check of each image) now waits while a large image's sizes are being made, usually a few seconds, instead of running at the same time; after 30 seconds it asks to try again in a moment (the API answers `503` with the code `image_busy`).

## [0.1.0] - UNRELEASED-DATE

### Added
- Server skeleton: axum on tokio, graceful shutdown, structured logging.
- Host-aware routing for the `split`, `single` and `local` deployment modes; unknown hosts get `421`.
- SQLite with WAL, separate read/write pools, migrations, automatic backup before migrating an existing database.
- `/healthz` endpoint and `fpost healthcheck` command.
- Multi-stage Dockerfile (distroless, non-root), Docker Compose files and Caddyfiles for `split` and `single`.
- CI (fmt, clippy, tests, cargo-deny, Docker smoke test) and multi-arch image release workflow.
- Admin layout shell: desktop sidebar fixed at the screen height, mobile tab bar and "More" page, light and dark styles that follow the system.
- Admin UI in English and Vietnamese, chosen from the browser language.
- Self-hosted admin fonts (Be Vietnam Pro) and CSS, served with cache-busting URLs.
- Typed errors: internal details are logged, never shown; settings repository and service layer.
- First-run setup at `/admin/setup` with a one-time token printed in the log.
- Sign-in with a username (3 to 64 letters, digits and `. _ - @`, unique ignoring case) and password, and sign-out; passwords hashed with argon2id, at least 12 characters, common passwords refused.
- Sign-in rate limiting per client IP and per username: after 5 failures, locks of 1 to 15 minutes.
- Sessions stored as SHA-256 hashes with a 7-day idle and 30-day absolute lifetime; `__Host-` cookies in `split` and `single` mode.
- CSRF tokens and a same-origin check on every state-changing admin request; admin pages sent with `Cache-Control: no-store`.
- Settings: change username and change password behind folding rows (signs out other devices), sign out all other devices, admin language and colour mode per account.
- Audit log of setup, sign-in, sign-out and account changes.
- `fpost create-admin` command to create the administrator or reset its password; it refuses to create a second administrator.
- Post core (no editor yet): posts, revisions, tags and an FTS5 search index.
- Rich text rendered on the server from TipTap JSON through an allow-list of nodes, marks and attributes, then sanitised again with ammonia; YouTube and Vimeo embeds from a video ID only.
- Drafts with autosave (one autosave per post that never changes published content), a revision history and restoring an older revision.
- Publishing, scheduling, unpublishing, trash, restore and purge; every change is audited, and nothing is deleted automatically.
- Slugs from titles with Vietnamese accents removed (`Đường về nhà` → `duong-ve-nha`), unique with `-2`, `-3` suffixes.
- Accent-insensitive search that ignores query syntax typed by readers.
- Post list at `/admin/posts` with status tabs, search, paging and icon buttons for view, edit and trash.
- Rich-text editor (TipTap) with toolbar, images by URL, callouts and YouTube and Vimeo embeds; its own Content-Security-Policy; the JavaScript bundle is built by esbuild and embedded in the binary.
- Autosave through `POST /api/v1/posts/{id}/autosave` (retries with back-off, local copy in the browser when the session ends) and `POST /api/v1/posts` to create drafts; every API response carries `API-Version: 1`.
- Save, publish, schedule, unschedule and unpublish from the editor; admin times shown and entered in the browser's time zone.
- Revision history with restore, and trash, restore and permanent delete from the post list.
- Signed preview links (`/preview/{token}`, valid for 30 minutes) shown on the public host.
- CI job "editor bundle": installs with `npm ci`, checks JavaScript licences, runs the tests and builds the bundle; the Docker image builds it in a Node stage.
- Public blog: home with paging, a `/posts` list, a header that stays at the top (with a soft shadow and no bounce at the page ends) and marks the current section, post pages with table of contents, reading time and previous/next links, tag list and tag pages, accent-insensitive search (one search box: the header keeps the query on wide screens, the page has its own on phones; matches are highlighted), RSS feed (`/feed.xml`, linked from the footer), `sitemap.xml` and `robots.txt`.
- Theme engine (minijinja) with the built-in `default` theme and a documented contract v1 ([docs/themes.md](docs/themes.md)): English and Vietnamese string catalogs, strict undefined variables, a render fuel limit, assets at hashed immutable URLs.
- Self-hosted fonts in the theme: Be Vietnam Pro, Literata, Inter and Source Serif 4 (SIL OFL-1.1, licence file per family); Inter and Source Serif 4 are new post-font choices in the editor.
- Site settings: description, language (`en` or `vi`) and time zone for public dates (Settings, Site section).
- Site logo and page icon (Settings, Site section): the logo shows before the blog name in the header; the icon is used for the browser tab and the home screen, with the theme's icon when none is set. PNG, JPG or WebP up to 2 MB (the icon also ICO, square, at least 180 × 180); picking a file saves it, a × removes it. Served from `/site-image/` by content hash.
- Public headers: Content-Security-Policy without inline scripts, `ETag` with `304`, `no-store` for search and 404 pages.
- In-memory page cache (32 MiB) cleared on any content change (writes that fail with a 4xx, draft creation, autosave, preview links, logout and account forms keep it; a new year clears it; in `local` mode only configured and loopback hosts are stored), and a scheduler that publishes scheduled posts every minute.
- Heading anchors, an outline and a word count are stored with each revision (migration 0004).
- Admin dashboard: post counts by status, posts published this month (in the site time zone), the next scheduled post, a link to the trash and the five most recent posts.
- Localised admin error pages (400, 403, 404, 409, 500) that keep the status code and never show internal details.
- "Coming in a later version" pages for Images, Themes, Storage, Import and Notifications instead of a 404.
- Hourly database maintenance job: removes expired and idle sessions, checkpoints the WAL, runs `PRAGMA optimize` daily and `PRAGMA integrity_check` weekly.
- Release upgrade test: every released database fixture in `tests/fixtures/upgrade/` must migrate and render with the current code.
- `scripts/smoke-modes.sh`, a smoke test of the `local`, `split` and `single` modes against a Docker image or a binary, run in CI.
- Preview links render through the theme, with the banner in the site language and a policy that allows the theme's styles and fonts.
- `SESSION_SECRET` (or `SESSION_SECRET_FILE`) of at least 32 bytes is required in `split` and `single` mode.
- The admin `Content-Security-Policy` and `X-Robots-Tag` headers apply in every deployment mode.
- Heading ids are cut to at most 80 characters after the `h-` prefix, counting the `-2`, `-3` suffix added on repeats.
- Caddyfiles allow admin request bodies of up to 110 MB, so zip uploads up to the default 100 MB limit pass the proxy.

[Unreleased]: https://github.com/featherpost/featherpost/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/featherpost/featherpost/releases/tag/v0.1.0
