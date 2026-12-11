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

**Phase 1 product choices.** One administrator in v0.1 (roles in v0.4). Admin UI in English and Vietnamese from v0.1. No comments. Search with SQLite FTS5. Default upload limits: image 20 MB, zip 100 MB, 2,000 files per zip (editable in Settings).

### Non-functional targets

| Area | Target |
|------|--------|
| Memory | Idle RSS well under 100 MB for the app; full stack (OS, Docker, Caddy, app, Litestream) under 550 MB |
| Throughput | Cached public pages: thousands of requests per second on 1 vCPU (to be confirmed in [benchmarks](benchmarks.md)) |
| Startup | Under 1 second to healthy, excluding migrations |
| Durability | No automatic deletion of content; continuous off-site DB replication when configured |
| Privacy | No telemetry; all assets (fonts, editor, viewers) self-hosted |
| Portability | Full export/import; images for `linux/amd64` and `linux/arm64` |

## 3. Context

```
 Readers ──HTTPS──► blog.example.com ─┐
                                      │            ┌──────────────── VPS / Docker ─────────────────┐
 Admins  ──HTTPS──► admin.example.com ├──► Caddy ──┤ featherpost (Rust, axum/tokio) ── SQLite (WAL) │
                                      │   (TLS)    │        │                          media/      │
 Iframes ──HTTPS──► pages.example.com ┘            │        │                          pages/      │
                                                   │   Litestream ──► S3 / R2 / B2   themes/     │
                                                   └───────────────────────────────────────────────┘
                                         Notifications: SMTP · Telegram/Discord/Slack webhooks
```

- **Caddy** terminates TLS (automatic certificates) and compresses responses; everything, the pages host, `/p/` and `/media/` included, is proxied to the app, and Caddy has no access to the data folder. The app serves the files of HTML posts itself so that drafts, older versions and trashed posts stay private (only the current version of a published post is public; previews use a signed token) and every response gets its isolation headers ([decision 44](decisions.md)); it serves stored images too, so their `nosniff` and sandbox headers come from one place in every mode ([decision 49](decisions.md)).
- **featherpost** is a single binary: public site, admin, rendering, imports, background jobs.
- **SQLite** in WAL mode is the only database. **Litestream** (optional) replicates it continuously off-site.

## 4. Deployment modes

| Mode | Hosts | Isolation | Restrictions |
|------|-------|-----------|--------------|
| `split` (default for servers) | `PUBLIC_HOST`, `ADMIN_HOST`, `PAGES_HOST` | Three origins | none |
| `single` | `PUBLIC_HOST` only; admin under `/admin`, HTML posts under `/p/` | HTML posts get `Content-Security-Policy: sandbox` (opaque origin) | JavaScript in uploaded themes is disabled |
| `local` | any host, HTTP | HTML posts under `/p/` with the same CSP sandbox as `single`; nothing else | for localhost/LAN testing only |

The app chooses its router from the `Host` header. In `split` mode the public host never serves `/admin`, the admin host serves only admin routes, the pages host serves only the files of HTML posts, and unknown hosts receive `421 Misdirected Request`. `/healthz` answers on every host.

## 5. Security model

The main risk is untrusted code: JavaScript inside static HTML posts and uploaded themes. The design keeps it away from admin sessions. Threats, every control and the review checklist are in [security.md](security.md).

| Boundary | Mechanism |
|----------|-----------|
| HTML posts vs. everything else | Served by the app from `PAGES_HOST` (split) or under `/p/` (single, local), with CSP `sandbox` in every mode; embedded with `<iframe sandbox>` without `allow-same-origin`; `frame-ancestors` limited to the public host; the frame's height comes from an injected script and one hashed listener on the post page, the only script a public page may run |
| Theme JavaScript vs. admin | Admin lives on its own origin; the session cookie (`__Host-session`) is host-only on `ADMIN_HOST`; CORS blocks reads; CSRF tokens block writes |
| Theme/draft preview | Never rendered on the admin origin. Admin issues a signed, short-lived preview token; preview renders on the public host |
| Rich-text content | Stored as structured JSON; the server renders HTML from an allow-list of nodes and attributes, then sanitizes with ammonia |
| Uploads | Size and count limits, extension and magic-byte checks, safe zip extraction (no `..`, absolute paths or symlinks; zip-bomb ratio check), content-hash file names; one heavy upload at a time, and no image is stored or checked by an import analysis while the media job decodes one; imports never fetch a URL; stored images served with `nosniff` and a sandbox CSP |
| Accounts | argon2id passwords, optional Google sign-in (OIDC + PKCE) restricted to pre-approved users, login rate limiting, audit log |
| Container | Distroless image, non-root user, read-only root filesystem, memory limit; only `/data` is writable |

## 6. Content model

- **Rich-text post** (`kind = text`): edited with TipTap; stored as ProseMirror JSON plus rendered HTML and plain text; every save creates a revision.
- **HTML post** (`kind = html`, impl.): an uploaded `.html` file or `.zip` stored as an immutable version under `pages/<post_id>/v<n>/`, shown inside the theme's frame through an auto-resizing iframe (`embedded`) or on a bare page with a thin bar (`fullscreen`). A new upload adds a version; rollback makes an older one current again. Lists, search, tags, the feed and the sitemap show it like a text post (excerpt and reading time from the page's text). A folder, or a zip with a report and a choice of entry page, goes through the import.
- **Import** (`.md`, `.html`, folder or zip; impl.): three steps. (1) Upload: a file, several files or a folder (desktop), files or a `.zip` (phones); folders and several files are zipped in the browser, keeping sub-folders. (2) Report: kind and entry file (changeable), images matched, missing (they can be added) or external, skipped files, front matter used, links removed, warnings, and a note listing JPEGs that carry a GPS location (it is removed when they are stored). (3) Confirm: a **draft** is created and opened. One import is one post. Markdown (at most 512 KiB a file) becomes ordinary rich text (pulldown-cmark, mapped onto the editor's nodes; raw HTML dropped except `<img>` and `<br>`); its images go into the media store at the place they appear; a missing image becomes a visible "missing image" box; remote images stay remote and are never fetched. Front matter gives the title (else the leading h1, else the upload's file name), slug, tags (at most 20, each cut to 50 characters with a warning), summary and a past date kept as `published_at`. HTML bundles become HTML posts through M8's code, keeping their folder structure. Sessions are kept on disk for 24 hours.

## 7. Themes

- Three levels: theme options (form generated from `theme.toml`), skins (CSS over a parent theme), full themes (minijinja templates, CSS, optional JS, fonts).
- Upload pipeline: validate the manifest → compile templates → render every page type with fixture data → install inactive → preview → activate. Versions install side by side; rollback re-activates an older version. A page that fails to render falls back to the default theme and notifies admins.
- **Theme store** (planned, v0.4): a Git registry (`featherpost/themes`) publishes a signed `index.json` to GitHub Pages; each entry pins a release zip by SHA-256. Installing from the admin runs the same validation as a manual upload. No server is required.

## 8. Storage, backup and alerts

- Never auto-delete: soft delete to trash, explicit purge with confirmation and audit entry.
- Revisions for text posts; immutable versions for HTML posts.
- **Media store and images library (impl.; [decisions](decisions.md) 48, 64 to 69).** Images uploaded from the images library (`/admin/media`), the editor (image dialog, paste, drop; also the post's cover) or a Markdown import are stored once per content: `media/<aa>/<sha256>.<ext>`, named by the hash of the uploaded bytes, a `media` row and `post_media` references (covers count as a use). Before a file is linked into place its metadata is removed at byte level (EXIF with GPS, XMP, IPTC, comments, data after the image's end; the orientation is kept); v0.2 files are cleaned by the media job.
- **Variants.** One background job (`jobs::media_variants`) makes WebP copies 640, 1280 and 1920 px wide (quality 80, only those narrower than the picture), one image at a time, refusing more than 40 megapixels or more than 180 MiB of pixels while resizing (`MEDIA_DECODE_BUDGET_MIB`; the 40 MP cap is fixed), so the container stays under 256 MiB ([benchmarks](benchmarks.md)). The job and image handling for requests (storing an upload, each image of an import confirm, and the import analysis, which reads and cleans each image to check it) share one image work slot, served in turn: a request waits while an image is decoded (at most 30 s, then "try again in a moment", API `503 image_busy`), and the job waits for a store. An import confirm made while the job has a backlog takes about one decode longer per image, as they alternate. Text post pages get `width`, `height`, `srcset` and `sizes` from the media table when they are built; feeds and HTML posts are unchanged.
- **Deleting images.** There is no media trash: an image is deleted from the library (row, original, variants) only when no post (any revision, trashed posts included) and no cover uses it, after a confirmation; purging the last post that used it also removes it.
- Pre-migration backup with `VACUUM INTO`. Off-site backup goes through a storage adapter: any S3-compatible endpoint (Cloudflare R2, Backblaze B2, AWS S3, MinIO...) or local only. Litestream replicates the database; media and pages are synced through the same adapter. The provider recommended in the install guide is not decided yet.
- **Storage monitor (impl.; [decisions](decisions.md) 70 to 77).** `jobs::storage` reads the data disk 30 s after start and then every 10 minutes (parts by folder walk: images, HTML posts, trash, old revisions, database, other; the revisions share is carved out of the HTML and database parts so parts never overlap) and keeps the last reading in the `storage_snapshot` setting. The same run counts the orphan files (the walk of the "Orphan files" tool), so the Storage page shows that tool's estimate from the snapshot instead of walking the folders on every load; the tool's preview still walks them. Levels: warning at 80 %, critical at 90 %, blocked at 95 % or below 500 MB free. At blocked, uploads (images, HTML posts, imports, theme zips) are refused before the file is read; text editing, logo and icon uploads keep working. The dashboard and the Storage page show the level and a bar by part.
- **Alerts.** A level change raises a notification in the admin (`/admin/notifications`, bell with an unread count) and, when a channel is switched on, an email and a Telegram message. The SMTP server and the bot token come from environment variables; Settings › Alerts holds only the recipients, with a test send (once per 30 s). Going up notifies at once; going down is held for 6 hours except the return to normal; a climb from ok to warning within 6 hours of a back-to-normal notice waits for the 6 hours (critical and blocked never wait). Email and Telegram go through an outbox (`notification_deliveries`) that `jobs::notify` drains with retries; a failure never blocks the request that raised the notice.
- **Cleanup tools (impl.).** Storage › each tool shows a preview with "frees about X MB", then runs on the ticked items: largest files (read-only), unused images (no use, older than 24 hours), empty trash, old revisions (all but the 10 newest manual revisions or versions of each post not in the trash), recompress large originals (scaled to at most 2560 px wide, JPEG, PNG or WebP, the original replaced through a temporary file; JPEG and PNG keep their ICC colour profile, a WebP with one is not offered), orphan files (on disk but in no row, older than an hour, no links followed) and compact the database (`VACUUM`, only with free space at least the database's size). One run at a time app-wide; each item is checked again when its turn comes; a run is audited once and survives a panicking item (the run fails, the lock is released); a restart turns a run that was interrupted into `interrupted`. A failed run stores why in `cleanup_runs.error`: a stable code (`disk_full`, `vacuum_no_room`, `vacuum_too_big`) that the Storage page and the `cleanup.finished` notification show in the admin's language, else the error's text.
- **Update check (impl.; off by default).** Settings › System can check GitHub's latest release daily and raise one `update.available` notice per version; only `https://github.com/` release links are shown.

## 9. Out of scope (for now)

Comments (phase 1), newsletters/memberships, multi-site hosting, horizontal scaling, video hosting, server-side document conversion (LibreOffice is too heavy for the target hardware).
