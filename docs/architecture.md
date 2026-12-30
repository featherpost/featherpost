# Architecture

## 1. Principles

1. **One process, one binary.** No Redis, no external database, no message queue. (The theme kit `fpost-theme` is a second binary, but it is an author's tool and never part of a running blog.)
2. **Read-mostly.** Public pages are cached as rendered HTML; a page view should cost almost no CPU.
3. **Never lose data.** Soft delete, revisions, backups before migrations.
4. **Nothing compiles on the server.** CI builds images; servers pull them.
5. **Untrusted content is isolated** by origin (see [system design §5](system-design.md#5-security-model)).

## 2. Code layout

Implemented unless marked *(planned)*. Diagrams: [components](uml/components.md), [sequences](uml/sequences.md), [deployment](uml/deployment.md). Rules for where new code goes: [conventions §2](conventions.md#2-code-organization).

The repository is a Cargo workspace with one `Cargo.lock`: the server is the root package (`featherpost`), and `crates/` holds the theme library and the theme kit (see "Crates" below).

```
Cargo.toml             [workspace] (members crates/fp-theme, crates/fp-theme-kit), shared [workspace.dependencies], the server [package]
src/
├── main.rs            CLI arguments (serve | migrate | healthcheck | create-admin | restore | theme check), the dispatch, the tokio runtime; `theme check` runs before config, logging and the runtime
├── cli/               the binary's own modules (declared by main.rs, not lib.rs): serve.rs (server, jobs, bounded graceful shutdown), restore.rs (`fpost restore`),
│                      create_admin.rs, logging.rs (text or JSON logs, the ureq cap)
├── lib.rs             module exports (integration tests use the library)
├── config/            mod.rs (re-exports, redacted Secret), env.rs (Config from the environment, checks), sites.rs (DeployMode, host classification (Site), origins),
│                      dirs.rs (data folder layout), backup.rs (S3, passphrase, Google client), smtp.rs (SMTP_URL), heartbeat.rs (HEARTBEAT_URL and interval),
│                      proxies.rs (TRUSTED_PROXIES)
├── db.rs              SQLite pools (1 writer, N readers), pragmas, migrations, pre-migration backup, timestamp format
├── app.rs             AppState; host-aware router; security headers; request tracing
├── healthcheck.rs     tiny HTTP client for `fpost healthcheck` (image has no curl)
├── error.rs           AppError → HTTP response (generic text; details only in logs)
├── page_cache.rs      in-memory cache of rendered public pages (32 MiB, cleared as a whole)
├── repo/              SQL per aggregate: settings, users (roles, locks, last sign-in, active admin count), sessions, account_links (invite and reset links by token hash), user_identities (linked Google accounts), audit, views (page views per day), notifications (+ deliveries), backups (runs, content counter; + backup_objects.rs remote objects, packs, files sent; + backup_snapshot.rs the database copy), cleanup (cleanup runs; + cleanup_tools.rs what the tools read), site_images, posts (row, writes, lookups; + post_lists.rs admin and blog lists, feed, sitemap; + post_search.rs FTS5 index), revisions, tags, themes, html_posts (HTML post versions), about (the `about_page` row, its PDF fields and the post that holds the page), media (rows, post references, purge release; + media_library.rs library queries; + media_processing.rs variants, cleaning state, recompression); a split aggregate's sibling files are re-exported by its main file
├── services/          business rules and transactions; ServiceError; settings, auth (setup, sign-in, sessions), users (account changes),
│                      access (the acting user's role: `can`, `require`, `require_post` own-or-any, `require_admin`; refusals are `NotFound`),
│                      accounts/ (Members: links.rs: link kinds, reset links 1 h, link email, 90-day link purge; invites.rs: invite links 48 h,
│                      accepted with the invited Google account, then a first-time setup with a password; members.rs: list, role change, lock and unlock, sign out everywhere, last-admin rule),
│                      posts/ (edit.rs drafts and revisions, fields.rs revision and field checks, preview.rs, lifecycle.rs, listing.rs admin
│                      list and paging, public.rs public read side, checks.rs permissions and audit, special.rs the About page and the portfolio: which post it is, its uploaded content
│                      and the swap between its kinds), tags, slugs, search (FTS5 query building),
│                      themes/ (takes `ThemeParts`, not `AppState`; keys.rs theme keys and version order; install.rs install through
│                      `fp_theme::check::check_zip`, delete; listing.rs installed themes, screenshots; load.rs activate, preview, startup load;
│                      options.rs saved options, catalog keys for the library's error codes; export.rs an installed theme as a zip),
│                      theme_store/ (mod.rs the store on GitHub Pages: requests, one-hour cache, pictures, install through `themes`;
│                      index.rs the signature and checks of the index),
│                      audit (the audit log page: one page of rows by group and actor, the actors; `AuditView`),
│                      views (page views: the counter in memory, its writes, the numbers for the admin with the 30 days before and per post; an author sees their own posts only),
│                      html_posts/ (bundle.rs bundle checks, text.rs page text scanner, upload.rs create and add version, versions.rs versions,
│                      rollback, display mode, edit.rs details, special.rs an upload as the About page or the portfolio; takes `HtmlParts`),
│                      about/ (the About page, takes `AboutParts`: overview.rs what Blog › About shows, blank.rs start the page with an empty
│                      draft, delete.rs "Delete page"),
│                      portfolio/ (the portfolio, takes `PortfolioParts`: overview.rs what its screen shows, pdf.rs the one file `pages/cv/<sha256>.pdf`: checks,
│                      rename into place, row and audit in one transaction, old file removed after, links.rs the two links with the blog, delete.rs "Delete page"),
│                      staging (temp folder, write, rename into place; the app-wide upload slot; `.tmp-*` sweep),
│                      health (the checks of `/healthz`: database, disk write), heartbeat (pings the outside monitor of `HEARTBEAT_URL`), metrics (the numbers behind `/metrics`),
│                      site_reset ("Reset to defaults": the confirmation word, the wait for a running backup, the wipe),
│                      images (shared magic-byte sniffing and dimensions), site_images (logo, icon and cover, and the cover position),
│                      media/ (check.rs image checks; store.rs content-addressed store with metadata removal and the row; refs.rs post references;
│                      files.rs purge cleanup under the write lock; jobs.rs the media job's view of the table),
│                      image_clean/ (byte-level metadata removal: jpeg.rs, png.rs, webp.rs, gif.rs, exif.rs orientation kept),
│                      variants/ (WebP variants under the decode budget: decode.rs header checks, decoding, turning upright; make.rs the variants;
│                      shrink.rs recompressing an original; tests.rs),
│                      media_html (adds width, height, srcset and sizes to a text post's images at page build),
│                      library/ (the images library, takes `LibraryParts`: listing.rs list, filters, use in posts; manage.rs alt text, delete when
│                      unused; upload.rs upload),
│                      import/ (upload.rs, review.rs, confirm.rs: the three steps; content.rs the post or page content a
│                      Markdown confirm writes; lifecycle.rs list, cancel, sweep; report.rs report types;
│                      session.rs sessions on disk, owner, cap; entry.rs entry and kind; resolve.rs image resolution; images.rs image checks,
│                      GPS note; analyse.rs report and draft fields; html_refs.rs report-only scan of an HTML entry page); takes `ImportParts`,
│                      google (endpoints, PKCE, signed state shared by sign-in and Drive), user_identities (sign in, link, unlink),
│                      http_client (the shared outgoing HTTP agent and TLS setup, the loopback-host test),
│                      digest (SHA-256 of files and streams), part_file (a file moved into place only when whole),
│                      backup_error (why a backup step failed; shared by backup and remote so neither depends on the other),
│                      notifications/ (the admin notice centre: settings.rs Settings › Alerts channels; raise.rs; text.rs text, links, outgoing
│                      messages; listing.rs the page and read state; delivery.rs sending with retries), alerts (Settings › Alerts), senders (SMTP and Telegram),
│                      storage/ (disk.rs disk level; snapshot.rs the stored snapshot; measure.rs what the blog's files take; alert.rs the disk alert
│                      rule and the upload gate), updates (the optional release check), fonts, dashboard,
│                      backup/ (mod.rs: shared keys and parts, re-exports; settings (Settings › Backup), destinations, due,
│                      history, status; run (the turn and the run row) with run_steps (chain, skip test, snapshot, packs, upload) and run_finish
│                      (manifest, success bookkeeping, retention), work (the turn, working folder, sealing, packs and disk room every run shares),
│                      schedule, pack, crypt, manifest, retention, check; restore with restore_fetch, restore_data (data folder
│                      lock, moving aside) and restore_state; export with export_zip; connect (Drive, also from the terminal); alerts),
│                      remote/ (the backup destinations: the `Remote` trait and retry, archive, s3 with sigv4, drive (client) with
│                      drive_connect (OAuth, `drive.json`) and drive_api (shared HTTP side), stub and test_support for tests),
│                      cleanup/ (storage tools with preview and confirm: trash, revisions, unused, orphans (+ orphans_walk; also the files of `pages/cv/` that `about_page` does not name), largest, recompress
│                      (+ recompress_run), vacuum;
│                      tool.rs, preview.rs, run.rs and failure.rs drive them)
├── security/          passwords (argon2id, policy), tokens (random, SHA-256, constant-time compare), rate_limit, preview.rs (signed post, theme and page preview tokens),
│                      oauth_state.rs (signed OAuth state cookies: Drive connect, Google sign-in flow, invite setup and retry),
│                      permissions.rs (`Role`, `Perm` and `allows(role, perm)`: the permission table, pure data)
├── render/
│   ├── fonts/         catalog.rs: the app font catalog: ten OFL families embedded in the binary (`assets/fonts/`, fetched by `scripts/fetch-fonts.sh`, which checks every file against `assets/fonts/SHA256SUMS`; `tests/toolchain.rs` checks the committed files too), stylesheet.rs: the generated `fonts.css` and its version hash, preload links, head injection (`</head>`)
│   ├── i18n.rs        admin string catalogs (en, vi), Accept-Language negotiation
│   ├── doc/           TipTap JSON → HTML from an allow-list: document.rs (render, limits), writer.rs (nodes, marks, attribute checks), links.rs
│   ├── markdown/      Markdown → editor JSON (pulldown-cmark event stream, mapping table in mod.rs, bounded size and depth): convert.rs, builder.rs,
│   │                  events.rs, inline.rs, images.rs
│   ├── front_matter/  YAML subset (own reader, yaml.rs) and TOML front matter (toml.rs) → title, slug, tags, summary, date (block.rs)
│   ├── media_url.rs   the exact `/media/<aa>/<sha256>.<ext>` URL form and its `-<w>.webp` variants (pure); only originals are content URLs
│   ├── sanitize.rs    second pass with ammonia
│   ├── admin.rs       admin minijinja environment, t() and asset_url(), embedded assets
│   ├── slug.rs        slugs from titles
│   └── xml.rs         escaping XML writer for the feed and sitemap
│                      (the theme engine, public dates and the safe zip reader moved to the `fp-theme` library in M10)
├── jobs/              scheduler, maintenance, media_variants, storage, notify, update_check, views, cleanup, backup, heartbeat: see §7
└── web/
    ├── mod.rs         module list
    ├── health.rs      GET /healthz
    ├── metrics.rs     GET /metrics on its own listener (`METRICS_ADDR`), the response counter
    ├── site_images.rs GET /site-image/{kind}-{hash}.{ext}: the logo, icon and cover
    ├── public/        home, posts, about (the About page), portfolio (the portfolio and its PDF: on the blog, and a router of its own for `PORTFOLIO_HOST`), color_scheme (the reader's light/dark choice), tags, search, feeds (feed.xml, sitemap.xml, robots.txt), assets (theme files, nosniff + CSP), views (counts opened pages, outside the page cache), theme_preview (cookie layer: renders the site in the preview theme, banner, no cache), headers (CSP, ETag, 304), cache (the page cache layer), request (per-request site, theme and base context), contract (theme contract values), theme_render (rendering with the built-in fallback), not_found (themed 404); mod.rs holds the routes
    ├── client_ip.rs   client address through the reverse proxy (X-Forwarded-For)
    ├── cookies.rs     session and CSRF cookies per deploy mode
    ├── extract.rs     CurrentUser, PathParams, CsrfToken, CsrfForm, CsrfHeader, PeerAddr
    ├── upload.rs      upload kinds and limits, CsrfUpload (in memory), the shared multipart reading (CSRF field first, idle limit, upload slot, disk gate)
    ├── upload_file.rs CsrfUploadToFile and ApiUploadToFile (stream a multipart file to disk)
    ├── temp_upload.rs TempUpload: one file streamed to `tmp/upload/`, removed once its handler is done (HTML posts, the portfolio's PDF)
    ├── fonts.rs       GET /fonts/fonts.css (`?v=<hash>`) and /fonts/{file} (+ `OFL-<id>.txt`): on both hosts, no session, immutable cache with the version parameter, ETag and 304, `nosniff`
    ├── files.rs       FileBody: streams a regular file with its length (pages and media)
    ├── media.rs       GET /media/{aa}/{file}: exact names only (originals and variants), immutable cache, nosniff and sandbox CSP (public, admin and one-host routers)
    ├── middleware.rs  same-origin check, session requirement, `require_perm` (the route layer of the admin-only routers), no-store
    ├── preview.rs     GET /preview/{token}, /preview/theme/{token} and /preview/theme/exit (public routes only), rendered through the theme
    ├── pages.rs       the pages origin: files of HTML posts (current published version or signed preview), page and preview URLs, isolation headers
    ├── pages_file.rs  one stored file of an HTML post: path checks, content type, resize.js injection (files streamed; the script goes before the last `</body>`, found by reading the file backwards)
    ├── frame.rs       how public pages show an HTML post: iframe markup, the hashed height listener, CSP extension, the bare full-screen page
    ├── api/v1/        versioned JSON API used by the editor: mod.rs (router, ApiError and its same-origin answer, session check), posts.rs (create, autosave), media.rs (picker list, upload, alt text); see api.md §6
    └── admin/         mod.rs (routes, `gate(router, perm)` for the admin-only routers, page rendering with the role's `can` flags), csp.rs (the admin policy with `script-src` limited to `/admin/assets/`), auth.rs, setup.rs, blog.rs (Blog: routes, sections, the page) + blog_info.rs (name, description, language, time zone) + blog_about.rs (the About page: its routes, status, PDF) + about_text.rs (that page's own words in the editor) + blog_logo.rs (logo, icon and cover) + blog_fonts.rs (fonts with a live preview), settings.rs (routes, sections, the page) + settings_account.rs (Account, Admin appearance) + settings_admin.rs (Alerts, Backup form, System), audit.rs (the Audit log item: filters, paging, days) + audit_text.rs (the sentence and the link of each row), stats.rs (the Statistics page and each post's numbers) + views_chart.rs (their line chart as SVG, hover by CSS), dashboard.rs, more.rs, assets.rs,
                       posts.rs (routes, list, preview) + post_editor.rs (editor handlers), post_form.rs (editor form, status actions), post_editor_page.rs (editor page, CSP),
                       post_revisions.rs, post_trash.rs, post_html.rs (HTML post upload, page, versions, rollback),
                       themes.rs (upload, activate, preview, delete, options, screenshot) + theme_store.rs (Blog › Theme › Theme store) + themes_section.rs (Blog › Theme: cards, options form, summary),
                       import.rs (the import's routes and handlers: upload, report with entry change and added images, cancel) + import_confirm.rs (step 3, the confirm) + import_pages.rs (step 1, the step 2 report, the import's 404),
                       media.rs (images library: upload, alt text, delete with confirmation) + media_library.rs (the page: grid, filters, search, details, cover pick),
                       users.rs (Members: list, person sheet, role, lock, unlock, sign out) + user_links.rs (invite, renew, revoke, reset link, send by email),
                       invite.rs (the public `/admin/invite/{token}` and `/admin/reset/{token}` pages) + invite_setup.rs (after Google: the invite page again, the first-time setup),
                       google.rs (Google sign-in and invite acceptance: starting a flow) + google_callback.rs (the callback for every purpose), notifications.rs,
                       storage.rs (Lưu trữ: usage, backup history, run progress) + storage_tools.rs (a cleanup tool's preview and confirm),
                       backup.rs (run now, progress, Drive connect) + backup_status.rs (Settings › Backup, Storage card, dashboard tile) + backup_history.rs (Storage › Backup history),
                       site_reset.rs (Settings › System › Reset to defaults), export.rs, errors.rs
(planned)
└── notify/            webhooks (Discord, Slack); email and Telegram are in services/senders
migrations/            numbered SQL migrations, embedded at compile time
tests/                 HTTP integration tests (tower::ServiceExt::oneshot against the router), service tests (posts), layer rules, roles.rs (every admin and API route as each role; fails when a route has no row)
themes/default/        the built-in theme (theme.toml, templates, locales, assets: logo, screenshot, style.css), embedded in the binary; see [themes](themes.md)
templates/admin/       admin templates and locales/{en,vi}.toml, embedded in the binary
assets/admin/          admin CSS and fonts (Be Vietnam Pro, OFL-1.1), embedded in the binary
assets/pages/          resize.js, added to every served page of an HTML post; embedded in the binary
tests/fixtures/markdown/ golden Markdown → editor JSON pairs, also checked against the editor schema by web/test
examples/              developer programs: the upgrade fixture, benchmark data and pictures
scripts/               fetch-fonts.sh, smoke-modes.sh (Docker smoke test), bench-variants.sh (memory check), ci-changes.sh (which checks a PR needs)
deploy/                Compose files, Caddyfiles, .env.example
build.rs               embeds web/dist (or a stub plus a cargo:warning when the bundle is missing)
web/                   admin JavaScript: TipTap editor and autosave, the import screens (fflate zipping, upload queue) in web/src/, tests in web/test/, esbuild writes web/dist/ (not committed; Node 24 only to build it)
crates/
├── fp-theme/          library `fp_theme` (0.1.0): the theme core, no HTTP, database or runtime
│   ├── src/           theme/ (render.rs: the Theme value, render, fuel and output limits; strings.rs: catalogs and t(); filters.rs: date and iso;
│   │                  load.rs: themes from entries or a folder, with error.rs, manifest.rs, layout.rs (allowed files, no scripts) and assets.rs (hashed
│   │                  assets, stylesheet URLs); builtin.rs: the embedded default theme; options.rs; samples.rs: sample pages and their render,
│   │                  sample_data.rs: the sample site, pre-rendered "every block type" body), dates.rs (public dates, RFC 2822 and 3339),
│   │                  archive.rs (safe zip reading), head.rs (finds `</head>` for the font links), check.rs (`check_zip`, the upload limits), csp.rs (public, asset and sandbox policies), folder.rs (walk, skip list,
│   │                  fingerprint), pack.rs (deterministic zip), report/ (check of a folder or zip: input.rs, verdict.rs, output.rs for text and JSON)
│   └── tests/         dependency allowlist, folder, pack, report goldens (shared by both binaries' CLI tests), fixtures/minimal
└── fp-theme-kit/      package `fp-theme-kit`, binary `fpost-theme` (0.1.0): new, dev, check, pack
    ├── src/           main.rs (clap, exit codes), pack.rs (atomic write), starter.rs (embedded starter, `new`), dev/ (axum preview server: server.rs routes, state and host check; reload.rs reload by polling; serve.rs theme pages and assets; kit.rs the kit page and settings; pages.rs: kit and error page HTML)
    ├── starter/       the starter theme (AGPL-3.0-only), embedded in the binary
    ├── assets/        logo, icon and cover placeholders for `fpost-theme dev`
    └── tests/         cli, pack, starter, dev
```

### Crates

- `fp-theme` depends on no other crate of the workspace. Its dependencies are on an allowlist (`crates/fp-theme/tests/deps.rs`): no axum, tower, sqlx or tokio. The `builtin` feature embeds `themes/default/`.
- `featherpost` (the server) depends on `fp-theme` with `builtin`. It keeps what needs HTTP, SQL or its admin catalog: upload, install, preview, activation, options, the public routes, and `render::doc` with ammonia (the library holds the "every block type" sample pre-rendered, kept true by `tests/theme_sample_doc.rs`).
- `fp-theme-kit` depends on `fp-theme` without `builtin`, plus axum and tokio for `fpost-theme dev`. Nothing depends on it, and the Docker image does not contain it.
- Upload, `fpost theme check` and `fpost-theme check` all call `fp_theme::check::check_zip`, so they cannot disagree. Versions: the server keeps `vX.Y.Z` tags; the kit is tagged `fp-theme-kit-vX.Y.Z`; the library is versioned in its `Cargo.toml` only ([conventions §7](conventions.md#7-versioning-and-releases)).

## 3. Layers

```
HTTP → tower middleware (trace, security headers, admin: same-origin, session, no-store, [body limit])
     → route layer on admin-only routers: require_perm(perm) (admin 404 page, before the body is read)
     → extractors (CsrfForm checks `_csrf` against the CSRF cookie)
     → handlers (web::public / web::admin): parse input, call a service, render
     → services: rules, transactions, permission checks, audit
     → repo (sqlx) · storage (fs) · render
```

Rules:
- Handlers never run SQL directly: they call `services/`, which call `repo/`.
- Permission checks live in services, not only in handlers. Every service that reads or changes something a role restricts takes the acting user (`actor: &User`): it loads the object, answers `NotFound` when the actor may not see it, then calls `services::access` with the `Perm` of the action (own or any), which also answers `NotFound`. Lists are filtered in SQL for authors. CLI commands and jobs act as the system and call internal functions.
- **Two layers for admin-only screens** (impl., [decision 96](decisions.md)): `web::admin::routes` mounts the Blog, themes, Storage, backup, export, admin Settings and Members routers through `gate(router, perm)`, a `route_layer` running `web::middleware::require_perm` after the session check; the HTML post upload routes carry the same layer with `HtmlPostUpload`. It refuses with the admin 404 page before any extractor reads the body, so a refused upload never takes the upload slot. It reads the same table as the services (`security::permissions::allows`), so it only refuses earlier: removing it leaves the app as safe. A new admin-only router is mounted in that `gated` list; `tests/roles.rs` fails until the new route has a row for each role.
- Blocking or CPU-heavy work (zip extraction, image processing, hashing) runs in `tokio::task::spawn_blocking`. Images are decoded only by the media job (`jobs::media_variants`) and the cleanup tool that recompresses large images (`services::cleanup::recompress`), one image at a time app-wide (the image work slot below).
- **One heavy upload at a time, app-wide** (impl.): `services::staging::upload_permit()` is a semaphore of one shared by theme uploads, HTML posts and versions, import uploads, adding images to an import, import confirm and image uploads (library and editor). The upload extractors (`CsrfUpload`, `CsrfUploadToFile`) take the permit before reading the body (the CSRF field included); handlers pass it into the service, which moves it into its `spawn_blocking` closure (confirm: into its own spawned task) and gets it back with the result, so it is released only when the work ends, also when the client goes away. Cancel of an import waits for the permit itself. An upload waits at most 30 s for the slot (`staging::UPLOAD_WAIT`), then its body is dropped and it gets `503` (admin: the busy page; API: `upload_busy`); an upload body that sends nothing for 60 s (`staging::UPLOAD_IDLE`) ends as a broken upload, so a stalled client cannot keep the slot.
- **One piece of image work at a time, app-wide** (impl.): `staging::IMAGE_WORK` is a second semaphore of one. Storing an image (library and editor uploads, each image of an import confirm, a re-copy after a purge: read into memory, metadata removed, written) takes it on its blocking thread, waiting up to 30 s (`image_work_permit_blocking`); the media job takes it (`image_work_permit`) around the cleaning of a v0.2 file and around the decode, resize and encode. So no upload is stored while a variant decode runs, and the other way round: the later one waits. An upload takes the heavy upload slot first and this one inside it; the media job never takes the upload slot and holds this one only around blocking work, never across a database call, so there is no cycle. The semaphore serves the media job's queued wait before an upload's next try, and an import takes it per image, so the job gets a turn between the images of a long import.

## 4. Request flow

```
request ─► Router
            ├─ /healthz                       (any host)
            └─ fallback: dispatch(Host)
                 ├─ Site::Public   → public router        (split, PUBLIC_HOST)
                 ├─ Site::Admin    → admin router          (split, ADMIN_HOST; "/" → /admin)
                 ├─ Site::Pages    → pages router          (split, PAGES_HOST; nothing else is routed there)
                 ├─ Site::Combined → public + admin router (single / local), pages router nested at /p
                 ├─ Site::Portfolio → portfolio router     (split / single, PORTFOLIO_HOST; nothing else is routed there)
                 └─ Site::Unknown  → 421 Misdirected Request
```

The pages router (`web::pages`) is one router used in both places: the whole `PAGES_HOST` in `split` mode, everything below `/p` in `single` and `local` mode. Nested as a service, it sits outside the public layers (page cache, theme preview cookie, public CSP) and adds its own isolation headers to every response it gives, `404`s included.

The portfolio's own domain is configuration (`PORTFOLIO_HOST`), like the other hosts: `Config` checks it at start and `classify` names it. Where readers open the page is decided in one place, `Config::portfolio_url`: the domain if there is one, else `/portfolio` on the blog, except in `split` mode, where there is no address then. Without an address `services::portfolio::publish` refuses to publish, and `posts::publish` refuses the portfolio and leaves it to that function. A page that was published before the domain went away stays published in the database and comes back with the domain.

With `METRICS_ADDR` set, a second listener serves only `GET /metrics` (`web::metrics`); it never answers on the blog's hosts.

Public pages, tags and feeds go through the page cache (a hit skips the database and the template; a clear layer on admin and API writes, first-run setup and the scheduler empties it). A write clears unless it failed with a 4xx; writes that change nothing the blog shows keep the cache (the list is `web::middleware::keeps_page_cache`: draft creation, autosave, previews, sign-out, account, alert, system and backup settings, members, theme and image uploads, an import before its confirm); the scheduler also clears it when the year changes in the site time zone. In `local` mode only configured and loopback hosts get cache entries, so arbitrary `Host` headers cannot fill it. If the cache layer cannot read a rendered body it answers the public 500 with `no-store` and the public CSP. Previews, `/search`, 404s and assets are outside the cache.

A post page that shows an HTML post carries its own CSP (frame source and listener hash), which the page cache stores with the page so a cache hit sends the same policy.

Admin responses carry `X-Robots-Tag: noindex, nofollow`, `Content-Security-Policy: default-src 'self'; frame-ancestors 'none'; base-uri 'self'; script-src <admin origin>/admin/assets/` (the editor's own policy gets the same `script-src`; `web::admin::csp`) and `Cache-Control: no-store` (except versioned assets), in every deploy mode. Admin pages other than sign-in, setup, assets and the invite and reset link pages need a session, and the session lookup reads the account's role from `users` on every request; non-GET admin requests need a same-origin `Origin`/`Referer` and a CSRF token. All responses carry `X-Content-Type-Options: nosniff` and a referrer policy.

## 5. State

`AppState` (`src/app.rs`, each field documented there) holds shared handles only, grouped by purpose:

```rust
pub struct AppState {
    // configuration and storage
    pub cfg: Arc<Config>,
    pub db: Db,                                 // read pool (4, read-only) + write pool (1)
    pub pages: Arc<PageCache>,                  // rendered public pages (and their CSP), 32 MiB, cleared as a whole
    pub views: Arc<Views>,                      // page views not written yet
    // admin and sign-in
    pub admin: Arc<AdminTemplates>,             // embedded admin templates
    pub limiter: Arc<RateLimiter>,              // sign-in failures per IP and per username, in memory
    pub setup_token: Arc<Mutex<Option<String>>>,// one-time first-run token
    pub preview_key: Arc<[u8; 32]>,             // signs preview links
    pub google_endpoints, drive_endpoints,      // Google sign-in and Drive (a local server in tests)
    // themes
    pub theme, builtin_theme, preview_theme,    // active (swapped on activation), fallback, the one preview
    pub theme_switched_at, theme_failures,      // ends older previews; render failures already reported
    // background jobs: wake signals and shared readings
    pub media_jobs, notify_wake, cleanup_wake, backup_wake: Arc<Notify>,
    pub backup_progress, backup_manual,         // bytes sent by the run in progress; "Back up now"
    pub storage_snapshot, disk_probe, alert_lock, // last disk reading (a fixed one in tests); one alert check at a time
    pub senders: Arc<dyn Senders>,              // email and Telegram (a fake in tests)
}
```

Runtime: multi-threaded tokio with `WORKER_THREADS` (default 2).

## 6. Pipelines

### 6.1 Publishing a rich-text post (impl.)
`content_json` from TipTap → validate against the node schema → `render::doc` (allow-listed nodes, marks, attributes; URL schemes `https`/`mailto`) → ammonia → store revision with `body_html`, `body_text`, `fonts_used` → add `post_media` references (impl.; the cover too) → update FTS → audit → clear page cache. When a page is built, `services::media_html` adds `width`, `height`, `srcset`, `sizes` and `decoding` to its `/media/…` images from the media table (one query per page); the page cache keeps the result.

### 6.2 Import (folder, zip, `.md`, `.html`) (impl.)
Browser zips folders and several files with fflate (images and zips stored, text deflated; junk such as `.DS_Store` is dropped, files neither kind keeps are left out and named in a `skipped` field) → `POST /admin/import` takes the upload slot, creates `DATA_DIR/tmp/import-<32 hex>/` and streams the body to `upload.<ext>` while counting (100 MiB) and hashing → on a blocking thread: list the zip (no inflating), choose the kind and entry from the names (`index.html` → HTML; else `index.md`, `README.md`, the only root `.md`…; several candidates flagged) → Markdown: unpack only `.md` and PNG/JPEG/GIF/WebP files through the safe zip reader, convert the entry (at most 512 KiB) with `render::markdown` (pulldown-cmark), resolve each image reference inside the bundle, check each image (magic bytes, size, dimensions, GPS); HTML: M8's unpack into a temporary folder to read the entry page, plus a report-only scan of its `src`/`href` → `report.json` → step 2 (change the entry, add missing images, which rebuilds the report) → `POST …/confirm`: Markdown stores each image in the media store (content-addressed, metadata removed, hard link into place), then in one write transaction upserts the `media` rows, re-copies any file a concurrent purge removed, creates the draft (title, slug, tags, summary, past date as `published_at`, revision with `import_source`, search index), adds `post_media` and the audit row; HTML calls `html_posts::create_from_path` with the chosen entry. Then `meta.json` records the post and the rest of the folder is removed. A failure removes only the media files that confirm created (and no row uses). Sessions expire after 24 hours (maintenance). Expired sessions are removed without the upload slot (by `session::load` and by maintenance), so a confirm that crosses the 24-hour mark fails cleanly.

**For the About page.** An upload with `target=about` keeps the target in `meta.json` and takes the same steps. Its confirm decides inside its own write transaction, on the page as it is then: a page of the same kind gets a new revision (`posts::special::put_text`) or HTML version (`html_posts::put_page`); otherwise a new post takes its place (`posts::special::take_over`): the old page becomes `about_old`, a draft in the trash, and the new one gets its title, summary, status and date (no page yet: a draft). The title changes only when a Markdown file states one (front matter, or an h1 that is its first block, also when more h1s follow); an HTML `<title>` or the file name is used only while the page has none. The summary changes only when front matter has one; slug, tags and date are ignored. `about_page` records the file name and the revision or version it became. The confirm task clears the page cache itself after the commit, so a published page is fresh also when the client went away. The report's About part (title, live, what it replaces) is worked out each time step 2 is shown, not stored.

Conversion notes: the mapping from Markdown to editor nodes is the table in the module documentation of `src/render/markdown/mod.rs` (golden files in `tests/fixtures/markdown/`). Points worth knowing: the five GitHub alerts (`> [!NOTE]` …, nothing after the bracket) become callouts, while Obsidian callouts with a title (`> [!info] Title`), other kinds and foldable ones (`> [!tip]-`) stay quotes with their literal text; a leading h1 is removed only when it is the title, so when front matter has a different `title` the h1 stays, as an h2; a file with several h1 gives a post no title and keeps them all, while for the About page the first one, when it is the first block, is the title and is removed (a CV often has an h1 a section; `Options::leading_h1_is_title`, set from the session's target for the analysis and the confirm alike), the other headings mapped as in any file with several h1; a bare URL loses a trailing `)` only when that `)` has no matching `(` (GitHub's rule, so `…/Foo_(bar)` keeps it); a tag longer than 50 characters is cut, with a warning; the title falls back to the leading h1, then to the upload's file name without extension (a zip named `my-trip.zip` with an untitled `README.md` gives "my-trip"), and is cut to 200 characters with a warning.

Known limits: remote images and links are never fetched, so an `http(s)` image keeps loading from its original host (or breaks if that host goes away); on a case-insensitive file system (macOS by default) a zip holding both `A` and `a/b` can still fail with a server error instead of the clear refusal (Linux, and so Docker, is not affected); HTML posts keep their image files as uploaded (no metadata removal, no variants).

### 6.3 Theme activation (impl.)
Upload (≤ 20 MiB) → on a blocking thread, holding the image work slot (unpacking holds up to 50 MiB, so it never runs during an image decode): `fp_theme::check::check_zip` (the same function `fpost theme check` and `fpost-theme check` run): safe zip read (limits, path rules, top folder stripped) → allowed-file and no-script checks → manifest, catalogs, templates and options → render every template with sample data in `en` and `vi` → move into `DATA_DIR/themes/<name>/<version>/` and insert the `themes` row → optional preview (signed token, cookie on the public host; one preview theme in memory) → activate: store `settings.active_theme`, swap the active theme in `AppState`, clear the page cache, audit. Roll back = activate an older version. At startup `services::themes::load_active` loads the active theme and falls back to the built-in one (logged, setting kept) when it fails; at run time an uploaded theme renders on a blocking thread, two pages at a time, and a page that fails, waits more than 2 s for a slot or takes more than 5 s is rendered by the built-in theme instead. See [themes §10](themes.md#10-uploading-installing-and-switching).

### 6.4 HTML posts (impl.)
Upload (`.html` ≤ 10 MiB, or `.zip` ≤ 100 MiB; one heavy upload at a time, app-wide, the slot held until the unpacking ends) → the body is streamed to `DATA_DIR/tmp/upload/` (never whole in memory; the copy is removed afterwards, and the folder emptied at start-up) → on a blocking thread, the safe zip reader streams each file straight to `DATA_DIR/pages/.tmp-<random>/` (allowed extensions only, others skipped and listed; HTML files ≤ 10 MiB) → entry page found and read back → page text scan (title, first 100 000 characters of text → search body, word count, excerpt) → in one write transaction: post row (new post: draft, title from `<title>` or the file name), version row, set current, rename to `pages/<id>/v<n>/`, search index, audit → commit (any failure removes the files). A new version adds `v<n+1>` the same way; rollback only switches the current version (and the search text); nothing is ever deleted except by purge, which removes `pages/<id>/` after the commit. Serving: `web::pages` checks `public_version` (published, not trashed, current) or a page token, resolves the path inside the version folder, injects `resize.js` into HTML files and streams the rest. Showing: `web::public::posts` builds the frame (`web::frame`) as `post.body_html` for the theme, or the bare full-screen page, with the extended CSP.

### 6.5 Images (impl.)
Upload from the library (`POST /admin/media`, one or more files) or the editor (`POST /api/v1/media`, one file; paste and drop queue one at a time) → the upload slot is taken before the body is read → on a blocking thread, holding the image work slot (it waits while the media job decodes an image): `media::check_image` (magic bytes, 20 MiB, 16 384 px, 100 MP, never SVG) → copy into `media/.tmp-<random>/` while hashing the uploaded bytes → `image_clean` removes the metadata from the copy → hard link to `media/<aa>/<sha256>.<ext>` (the same bytes again find the existing file and row) → one write transaction: `media` row (`clean = 1`, `variants` NULL) and the `media.upload` audit row → notify the media job → `201` (API) or the library page. The media job then decodes the picture (`variants::make`), writes `<sha256>-<w>.webp` files, stores the `variants` JSON and clears the page cache, so the next build of a page using the image gets its `srcset`. Library writes: alt text (`media.alt`), delete only when unused (`media.delete`; row, then files). A post's cover is a `posts.cover_media_id` plus a `post_media` row, set from the editor's settings or the library's choose page.

## 7. Background jobs

| Job | Interval | Purpose |
|-----|----------|---------|
| scheduler (impl., `jobs::scheduler`) | 60 s | publish scheduled posts that are due, audit as the system, clear the page cache; stops on graceful shutdown |
| storage monitor (impl., `jobs::storage`) | 30 s after start, then 10 min (+ the upload gate reads the disk) | read the disk; on the first run and then every hour (every sixth run, and on every cleanup) also walk the data folders into parts and count the orphans, the runs between keeping the last parts; store `storage_snapshot`, run the alert rule (`services::storage`), raise `disk.level` notices; stops on graceful shutdown |
| notify (impl., `jobs::notify`) | 60 s, and woken after a notice is queued | send due `notification_deliveries` by email and Telegram (`services::senders`) with retries. At least once: a message whose send succeeded but whose `sent` mark was lost (process killed between the two) goes out again, so the mark gets three more tries, a stop waits between two sends (a send in progress gets 3 s), and an email keeps the same `Message-ID` (`featherpost-delivery-<id>@<admin host>`) on every attempt |
| backup (impl., `jobs::backup`) | 60 s, and woken by "Back up now" or a settings change | a manual backup when asked, the scheduled backup when a slot is due (a missed slot once, 5 min after start), the weekly restore check after a scheduled backup, the stale and "no backup place" alerts; a run cut off by a restart is marked interrupted at the next start |
| update check (impl., `jobs::update_check`) | first run 60 s after start, then checks every 600 s whether 24 h have passed | only when `update_check` is on: read the GitHub releases (`/releases?per_page=30`) and take the highest `vX.Y.Z` that is not a pre-release, raise one `update.available` notice per version |
| cleanup runner (impl., `jobs::cleanup`) | 60 s, and woken when a run starts | run the confirmed items of a storage tool one by one, one run at a time; at start a leftover `running` row becomes `interrupted` |
| media job (impl., `jobs::media_variants`) | after every store (`Notify`) and at start-up | one row at a time, oldest first, among `variants IS NULL` or `clean = 0` with fewer than 3 attempts: count the attempt, clean a v0.2 file in place, make the WebP variants on a blocking thread (the only image decoder: a 40 MP cap and a pixels budget, 180 MiB by default, `MEDIA_DECODE_BUDGET_MIB`), store the variants JSON or the skip reason, clear the page cache; a row out of attempts is closed with `variant_error` `failed` (or `clean`); stops on graceful shutdown, a cut-off row is retried at the next start |
| heartbeat (impl., `jobs::heartbeat`, only with `HEARTBEAT_URL`) | 30 s after start, then `HEARTBEAT_INTERVAL_MINUTES` (default 5) | run the checks of `/healthz` (`services::health`) and ping the outside monitor: `<url>` when they pass, `<url>/fail` with `database` or `disk` when not (`services::heartbeat`); tried once, 10 s limit; the first ping that does not get through is a warning, the next are quiet until one gets through |
| page views (impl., `jobs::views`) | 60 s, and once more when the server has stopped answering | write the views counted in memory (`services::views`) as sums per day; a failed write keeps them for the next turn, a crash loses at most about a minute |
| maintenance (impl., `jobs::maintenance`) | 1 h (first run 60 s after start) | every run: delete expired and idle (7 days) sessions, delete used, revoked or expired invite and reset links older than 90 days, notices older than 90 days with their deliveries, old backup runs, remove `.tmp-*` folders older than 1 h (by modification time) directly in `pages/`, `themes/`, `media/` and `tmp/` (one left in `pages/cv/` by an interrupted PDF upload is left to the orphan files tool), remove import sessions (`tmp/import-<32 hex>/`) older than 24 h (by `meta.json`, or the folder's time when it has none), `PRAGMA wal_checkpoint(TRUNCATE)`; daily: `PRAGMA optimize`, and audit rows removed (sign-in failures after 90 days, the rest after six months), and referrers of page views older than 400 days; weekly: `PRAGMA integrity_check` (a bad result logs an error and raises a critical notice). A failing step is logged and the others still run; stops on graceful shutdown |

At shutdown every job gets the stop signal and they share one 5-second deadline (`docker stop` kills after 10 s), whose last second is kept for writing the last page views; then the database is closed.

Every turn of every job runs inside `jobs::guarded` (the backup job uses the same `catch_panic`): a panic is logged as an error with the job's name and that turn counts as failed, and the loop goes on at its next turn, so one bad row cannot stop scheduled posts or notices for good while `/healthz` still answers ok.

What needs a person is never only logged: a failed weekly database check raises a critical notice (`db.integrity_failed`, sent by email and Telegram too); an uploaded theme failing on a real page raises `theme.render_failed` once per theme and template while the process runs; an alert that could not be sent after every attempt raises `alerts.delivery_failed` in the admin only, at most once a day per channel (a channel switched off or without a recipient is not reported).

## 8. Errors and logging

- `anyhow` at the edges (CLI, startup); typed errors (`thiserror`) at the service boundary ([conventions §1](conventions.md)); handlers map errors to status codes and never leak internals.
- `tracing` everywhere; `LOG_FORMAT=json` in containers. Never log secrets, passwords, tokens or full request bodies.

## 9. Build and deployment

- Multi-stage Dockerfile: cargo-chef dependency cache → release build → distroless `cc-debian12:nonroot` (≈30–40 MB image).
- Toolchain pinned in `rust-toolchain.toml` (Rust 1.100); keep `Cargo.toml` `rust-version` and the Dockerfile tag in sync.
- The image builds and ships only the server (`-p featherpost`); `fpost theme check` works in it. The theme kit is installed with `cargo install --locked --path crates/fp-theme-kit` (prebuilt binaries are planned).
- CI: fmt, clippy (`-D warnings`, the whole workspace, then the library and kit alone, without `builtin`), tests of the workspace, both binaries' `check --strict` on the starter theme, cargo-deny (`--workspace`). The Docker smoke test (deployment modes, `theme check` of the starter and of a copy with a script) runs in the release workflow on each architecture before the push, or by hand (`docker.yml`). Release: tag checked against `Cargo.toml`, CI, multi-arch image on native runners → GHCR, signed with cosign, with an SBOM and provenance.
