# System design

## 1. Product

Featherpost is a lightweight, self-hosted blog engine. Anyone can download it from GitHub and run a personal blog on a small VPS, a Raspberry Pi or a home server.

**Positioning.** Ghost and WordPress need a separate database server and 0.5–1.5 GB of RAM. Static site generators are light but have no admin panel. Featherpost targets the gap: an admin panel, themes switchable from the browser and first-class static HTML posts, in one container with SQLite.

## 2. Requirements

| ID | Requirement |
|----|-------------|
| R1 | Public blog: post list, post page, tags, search, RSS, sitemap |
| R2 | Admin: sign in; create, edit, delete, draft, publish and schedule posts |
| R3 | Rich-text posts written in the admin editor; import of `.md` files (single file or a folder/zip with images) |
| R4 | Static HTML posts (`.html` file, or folder/zip with CSS, JS, images), displayed in isolation |
| R5 | Switch the whole site's theme from the admin, without rebuilding; upload themes as `.zip` |
| R6 | Room to grow: multiple authors, roles, SEO, importers |
| R7 | Runs comfortably on **1 vCPU / 4 GB RAM** in Docker; nothing is compiled on the server |
| R8 | Content is stored permanently (trash, revisions, off-site backup); admins are warned before storage runs out and get cleanup tools |

**Phase 1 scope (until v0.3).** Content comes only from the admin editor, uploaded Markdown and uploaded HTML. Other formats (PDF, DOC/DOCX, spreadsheets, video files) are rejected with a clear message. Video is embed-only (YouTube, Vimeo). Attachments are planned after v1.

**Phase 1 product choices.** One administrator in v0.1; from v0.4 several accounts with three roles, administrator, editor and author, who join through invite links bound to an email and accepted with that Google account, and can sign in with Google (impl.; [decisions](decisions.md) 94 to 104). Importers, community themes in the theme store and password invites confirmed by an emailed code come after v0.4. Admin UI in English and Vietnamese from v0.1. No comments. Search with SQLite FTS5. Fixed upload limits: image 20 MiB, zip 100 MiB, 2,000 files per zip of an HTML post.

### Non-functional targets

| Area | Target |
|------|--------|
| Memory | Idle RSS well under 100 MB for the app; full stack (OS, Docker, Caddy, app) under 550 MB |
| Throughput | Cached public pages: thousands of requests per second on 1 vCPU (to be confirmed in [benchmarks](benchmarks.md)) |
| Startup | Under 1 second to healthy, excluding migrations |
| Durability | No automatic deletion of content; scheduled off-site backups (database snapshot and changed files) when configured ([decision 79](decisions.md)) |
| Privacy | No telemetry; all assets (fonts, editor, viewers) self-hosted |
| Portability | Full export/import; images for `linux/amd64` and `linux/arm64` |

## 3. Context

```
 Readers ──HTTPS──► blog.example.com ─┐
                                      │            ┌──────────────── VPS / Docker ─────────────────┐
 Admins  ──HTTPS──► admin.example.com ├──► Caddy ──┤ featherpost (Rust, axum/tokio) ── SQLite (WAL) │
                                      │   (TLS)    │        │                          media/      │
 Iframes ──HTTPS──► pages.example.com ┘            │        │                          pages/      │
                                                   │   backup job ──► Drive / S3     themes/     │
                                                   └───────────────────────────────────────────────┘
                                         Notifications: SMTP · Telegram (Discord/Slack webhooks planned)
```

- **Caddy** terminates TLS (automatic certificates) and compresses responses; everything, the pages host, `/p/` and `/media/` included, is proxied to the app, and Caddy has no access to the data folder. The app serves the files of HTML posts itself so that drafts, older versions and trashed posts stay private (only the current version of a published post is public; previews use a signed token) and every response gets its isolation headers ([decision 44](decisions.md)); it serves stored images too, so their `nosniff` and sandbox headers come from one place in every mode ([decision 49](decisions.md)).
- **featherpost** is a single binary: public site, admin, rendering, imports, background jobs.
- **SQLite** in WAL mode is the only database. Off-site backups are made by the app itself (a background job), not by a second process.

## 4. Deployment modes

| Mode | Hosts | Isolation | Restrictions |
|------|-------|-----------|--------------|
| `split` | `PUBLIC_HOST`, `ADMIN_HOST`, `PAGES_HOST` | Three origins | none |
| `single` | `PUBLIC_HOST` only; admin under `/admin`, HTML posts under `/p/` | HTML posts get `Content-Security-Policy: sandbox` (opaque origin) | the admin shares the blog's origin; the sandbox alone keeps HTML posts apart from it |
| `local` | any host, HTTP | HTML posts under `/p/` with the same CSP sandbox as `single`; nothing else | for localhost/LAN testing only |

Uploaded themes cannot contain JavaScript in any mode ([decision 41](decisions.md)). `single` is the simplest, and what the Quick set-up of `fpostctl init` chooses; `split` is safer, since each part has its own origin. A blog can start on one domain, and `fpostctl change-host` moves it to three later, or back.

The app chooses its router from the `Host` header. In `split` mode the public host never serves `/admin`, the admin host serves only admin routes, the pages host serves only the files of HTML posts, `PORTFOLIO_HOST`, the portfolio's own domain (optional in `single` mode, where the page is otherwise the blog's `/portfolio`), serves only that page, and unknown hosts receive `421 Misdirected Request`. `/healthz` answers on every host.

## 5. Security model

The main risk is untrusted code: JavaScript inside static HTML posts and uploaded themes. The design keeps it away from admin sessions. Threats, every control and the review checklist are in [security.md](security.md).

| Boundary | Mechanism |
|----------|-----------|
| HTML posts vs. everything else | Served by the app from `PAGES_HOST` (split) or under `/p/` (single, local), with CSP `sandbox` in every mode; embedded with `<iframe sandbox>` without `allow-same-origin`; `frame-ancestors` limited to the public host; the frame's height comes from an injected script and one hashed listener on the post page; no other public page runs a script |
| Theme JavaScript vs. admin | Themes carry none: it is refused at upload and public pages run `script-src 'none'`, in every mode (the one exception is the hashed listener on a page that embeds an HTML post). In `split` mode the admin also lives on its own origin, with the session cookie (`__Host-session`) host-only on `ADMIN_HOST`; CORS blocks reads; CSRF tokens block writes |
| Theme/draft preview | Never rendered on the admin origin. Admin issues a signed, short-lived preview token; preview renders on the public host |
| Rich-text content | Stored as structured JSON; the server renders HTML from an allow-list of nodes and attributes, then sanitizes with ammonia |
| Uploads | Size and count limits, extension and magic-byte checks, safe zip extraction (no `..`, absolute paths or symlinks; zip-bomb ratio check), content-hash file names; one heavy upload at a time, and no image is stored or checked by an import analysis while the media job decodes one; imports never fetch a URL; stored images served with `nosniff` and a sandbox CSP |
| Accounts | argon2id passwords, optional Google sign-in (OIDC + PKCE, impl.) for linked accounts only, with invites bound to an email accepted only with that Google account, login rate limiting, audit log |
| Roles (impl.) | Administrator, editor, author; every service checks the acting user's permission and ownership, admin-only routers also refuse in a route layer before the body is read; refusals are `404` (an author's HTML import is a `422` message); admin pages load scripts only from `/admin/assets/`, so HTML post files on the same origin cannot run there; one-time invite (48 h) and reset (1 h) links stored as hashes ([security §4.4](security.md#44-authorization)) |
| Container | Distroless image, non-root user, read-only root filesystem, memory limit; only `/data` is writable |

## 6. Content model

- **Rich-text post** (`kind = text`): edited with TipTap; stored as ProseMirror JSON plus rendered HTML and plain text; every save creates a revision.
- **HTML post** (`kind = html`, impl.): an uploaded `.html` file or `.zip` stored as an immutable version under `pages/<post_id>/v<n>/`, shown inside the theme's frame through an auto-resizing iframe (`embedded`) or on a bare page with a thin bar (`fullscreen`). A new upload adds a version; rollback makes an older one current again. Lists, search, tags, the feed and the sitemap show it like a text post (excerpt and reading time from the page's text). A folder, or a zip with a report and a choice of entry page, goes through the import.
- **Import** (`.md`, `.html`, folder or zip; impl.): three steps. (1) Upload: a file, several files or a folder (desktop), files or a `.zip` (phones); folders and several files are zipped in the browser, keeping sub-folders. (2) Report: kind and entry file (changeable), images matched, missing (they can be added) or external, skipped files, front matter used, links removed, warnings, and a note listing JPEGs that carry a GPS location (it is removed when they are stored). (3) Confirm: a **draft** is created and opened. One import is one post. Markdown (at most 512 KiB a file) becomes ordinary rich text (pulldown-cmark, mapped onto the editor's nodes; raw HTML dropped except `<img>` and `<br>`); its images go into the media store at the place they appear; a missing image becomes a visible "missing image" box; remote images stay remote and are never fetched. Front matter gives the title (else the leading h1, else the upload's file name), slug, tags (at most 20, each cut to 50 characters with a warning), summary and a past date kept as `published_at`. HTML bundles become HTML posts through M8's code, keeping their folder structure. Sessions are kept on disk for 24 hours.

## 7. Themes

- Three levels: theme options (form generated from `theme.toml`), skins (CSS over a parent theme), full themes (minijinja templates, CSS, fonts; no JavaScript, [decision 41](decisions.md)).
- Upload pipeline: validate the manifest → compile templates → render every page type with fixture data → install inactive → preview → activate. Versions install side by side; rollback re-activates an older version. A page that fails to render falls back to the built-in theme and raises a `theme.render_failed` notice for administrators.
- **Theme store** (impl.; the project's own themes, community themes later): a Git registry (`featherpost/themes`) publishes a signed index, `index.signed`, to GitHub Pages with the zips and pictures it names by SHA-256. Installing from the admin runs the same validation as a manual upload. No server is required.

## 8. Storage, backup and alerts

- Never auto-delete: soft delete to trash, explicit purge with confirmation and audit entry.
- Revisions for text posts; immutable versions for HTML posts.
- **Media store and images library (impl.; [decisions](decisions.md) 48, 64 to 69).** Images uploaded from the images library (`/admin/media`), the editor (image dialog, paste, drop; also the post's cover) or a Markdown import are stored once per content: `media/<aa>/<sha256>.<ext>`, named by the hash of the uploaded bytes, a `media` row and `post_media` references (covers count as a use). Before a file is linked into place its metadata is removed at byte level (EXIF with GPS, XMP, IPTC, comments, data after the image's end; the orientation is kept); v0.2 files are cleaned by the media job.
- **Variants.** One background job (`jobs::media_variants`) makes WebP copies 640, 1280 and 1920 px wide (quality 80, only those narrower than the picture), one image at a time, refusing more than 40 megapixels or more than 180 MiB of pixels while resizing (`MEDIA_DECODE_BUDGET_MIB`; the 40 MP cap is fixed), so the container stays under 256 MiB ([benchmarks](benchmarks.md)). The job and image handling for requests (storing an upload, each image of an import confirm, and the import analysis, which reads and cleans each image to check it) share one image work slot, served in turn: a request waits while an image is decoded (at most 30 s, then "try again in a moment", API `503 image_busy`), and the job waits for a store. An import confirm made while the job has a backlog takes about one decode longer per image, as they alternate. Text post pages get `width`, `height`, `srcset` and `sizes` from the media table when they are built; feeds and HTML posts are unchanged.
- **Deleting images.** There is no media trash: an image is deleted from the library (row, original, variants) only when no post (any revision, trashed posts included) and no cover uses it, after a confirmation; purging the last post that used it also removes it.
- Pre-migration backup with `VACUUM INTO` into `DATA_DIR/backups/`.
- **Off-site backups (impl.; [decisions](decisions.md) 79 to 86).** `jobs::backup` wakes every minute and takes a snapshot on the schedule chosen in Settings › Backup (every 1, 6, 12 or 24 hours from a start time in the blog's time zone; default every 6 hours from 03:00). One destination is active: **Google Drive** (connected from the admin with the owner's own OAuth client, scope `drive.file`) or an **S3-compatible bucket** (set by environment variables). There are no local copies.
  - **What is in a backup.** A consistent copy of the database (`VACUUM INTO` on a read connection, so the write lock is not held; sessions and notification deliveries are deleted from the copy first) and the files under `media/`, `pages/` and `themes/`. `tmp/`, `backups/` and `secrets/` are never included.
  - **Layout.** `snapshots/<stamp>.db.gz`, `manifests/<stamp>.json.gz` and `packs/<stamp>-<n>.zip`, each with `.age` added when encrypted. Files are sent incrementally: new or changed files go into packs of at most 256 MiB, one pack on disk at a time; a run starts only with twice the database size free plus 256 MiB (the snapshot and its sealed copy), and checks again before each pack for its size (twice when encrypted) plus 256 MiB, so it stops with `disk_full` instead of filling the disk the blog writes to; the manifest lists every file of the backup and its pack, and is written last, so a backup that has a manifest is complete. A local table (`backup_files`) remembers what was sent.
  - **Skip.** Triggers bump a change counter on every content write; a scheduled run with no change since the last good run is recorded as skipped and sends nothing. "Back up now" always runs.
  - **Encryption.** Optional, `BACKUP_PASSPHRASE` (at least 12 characters), the `age` format with a scrypt recipient at work factor 2^15 (about 32 MiB of memory), so the `age` tool opens the files. A new passphrase starts a new chain: every file is sent again in new packs.
  - **Retention.** The newest 7, 14 (default), 30, 60 or 90 backups are kept; older ones are deleted only after a run succeeds, with the packs no kept backup needs.
  - **Memory.** Everything is streamed: one 8 MiB upload buffer, one pack at a time, TLS through rustls and `ureq`; no AWS SDK.
  - **Weekly restore check.** Every 7 days the job downloads the newest backup's manifest and snapshot, runs `PRAGMA integrity_check`, counts posts and confirms every pack is still at the destination.
  - **Alerts.** A failed run, a failed check and more than 24 hours without a good backup raise notifications that also go out by email and Telegram; successes show only in the admin (Storage card, history, dashboard tile).
  - **Restore.** `fpost restore` on the new machine before `serve` (`--list`, `--snapshot`, `--check`, `--force`, `--from`, `--file`); the server must be stopped, which `DATA_DIR/restore.lock` enforces.
- **Storage monitor (impl.; [decisions](decisions.md) 70 to 77).** `jobs::storage` reads the data disk 30 s after start and then every 10 minutes (parts by folder walk, on the first run and then hourly: images, HTML posts, trash, old revisions, database, other; the revisions share is carved out of the HTML and database parts so parts never overlap) and keeps the last reading in the `storage_snapshot` setting. The same run counts the orphan files (the walk of the "Orphan files" tool), so the Storage page shows that tool's estimate from the snapshot instead of walking the folders on every load; the tool's preview still walks them. Levels: warning at 80 %, critical at 90 %, blocked at 95 % or below 500 MB free. At blocked, uploads (images, HTML posts, imports, theme zips, the portfolio's PDF) are refused before the file is read; text editing and logo, icon and cover uploads keep working. The dashboard and the Storage page show the level and a bar by part.
- **Alerts.** A level change raises a notification in the admin (`/admin/notifications`, bell with an unread count) and, when a channel is switched on, an email and a Telegram message. The SMTP server and the bot token come from environment variables; Settings › Alerts holds only the recipients, with a test send (once per 30 s). Going up notifies at once; going down is held for 6 hours except the return to normal; a climb from ok to warning within 6 hours of a back-to-normal notice waits for the 6 hours (critical and blocked never wait). Email and Telegram go through an outbox (`notification_deliveries`) that `jobs::notify` drains with retries; a failure never blocks the request that raised the notice.
- **Cleanup tools (impl.).** Storage › each tool shows a preview with "frees about X MB", then runs on the ticked items: largest files (read-only), unused images (no use, older than 24 hours), empty trash, old revisions (all but the 10 newest manual revisions or versions of each post not in the trash), recompress large originals (scaled to at most 2560 px wide, JPEG, PNG or WebP, the original replaced through a temporary file; JPEG and PNG keep their ICC colour profile, a WebP with one is not offered), orphan files (on disk but in no row, older than an hour, no links followed; the portfolio's PDF counts as named while `portfolio_page` names it, and a stray file in `pages/cv/` is listed as a leftover PDF) and compact the database (`VACUUM`, only with free space at least the database's size). One run at a time app-wide; each item is checked again when its turn comes; a run is audited once and survives a panicking item (the run fails, the lock is released); a restart turns a run that was interrupted into `interrupted`. A failed run stores why in `cleanup_runs.error`: a stable code (`disk_full`, `vacuum_no_room`, `vacuum_too_big`) that the Storage page and the `cleanup.finished` notification show in the admin's language, else the error's text.
- **Update check (impl.; off by default).** Settings › System can check GitHub's releases daily (the highest `vX.Y.Z` that is not a pre-release) and raise one `update.available` notice per version; only `https://github.com/` release links are shown.

## 9. Out of scope (for now)

Comments (phase 1), newsletters/memberships, multi-site hosting, horizontal scaling, video hosting, server-side document conversion (LibreOffice is too heavy for the target hardware).
