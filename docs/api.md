# HTTP API & CLI

Featherpost is primarily server-rendered HTML. This document lists every route, the hosts that serve it and its contract. **(impl.)** = implemented, otherwise planned.

## 1. Hosts

| Mode | Public routes | Admin routes | HTML posts |
|------|---------------|--------------|------------|
| `split` | `PUBLIC_HOST` | `ADMIN_HOST` (`/` redirects to `/admin`) | `PAGES_HOST` (impl.), served by the app; that host serves nothing else |
| `single` | `PUBLIC_HOST` | `PUBLIC_HOST/admin…` | `PUBLIC_HOST/p/…` (impl.), served by the app with the CSP sandbox |
| `local` | any host | any host `/admin…` | `/p/…` (impl.), as in `single` |

The portfolio is a page of the blog in `single` and `local` mode (`/portfolio`, [§4](#4-public-routes)) and has a host of its own in `split` mode, `PORTFOLIO_HOST`. `single` mode can have that host too: the page is then there, and its addresses on the blog lead to it. The host serves only these, and a plain `404` for everything else:

| Path on the portfolio's domain | Description |
|------|-------------|
| `/` | The portfolio while it is published, else a plain `404`: the uploaded HTML page in a frame that fills the window, built by the server outside the theme. A thin bar above it has the link to the blog (while that switch is on) and the PDF's button; without either there is no bar. `Cache-Control: no-cache` and an `ETag`; never kept in the page cache |
| `/cv.pdf` | Its PDF, as a download: `application/pdf`, `Content-Disposition: attachment` with the uploaded name, `Cache-Control: no-cache` and an `ETag` (`304` on a match), read from disk. `404` when the page is not published, has no PDF, or the file is missing |
| `/site-image/…` | The blog's icon, beside the link to the blog |
| `/p/{post_id}/…` (`single` only) | The page's own files; those of other posts are a `404`. In `split` mode they come from `PAGES_HOST` |

In `split` mode without `PORTFOLIO_HOST` no host serves the page, published or not, and the files of its post are a `404` (signed previews still work).

Requests to other hosts get `421 Misdirected Request`. `/healthz` answers on every host (on the pages host too, as plain JSON without the pages isolation policy).

## 2. Common behaviour

| Item | Contract |
|------|----------|
| Security headers (impl.) | `X-Content-Type-Options: nosniff`, `Referrer-Policy: strict-origin-when-cross-origin` on all responses; admin adds `X-Robots-Tag: noindex, nofollow` and a strict CSP |
| Forms (impl.) | `application/x-www-form-urlencoded` or `multipart/form-data`; every state-changing request needs a CSRF token (form field `_csrf` or header `X-CSRF-Token` for scripts) |
| JSON endpoints (impl.) | Only under a versioned prefix `/api/v{N}/` (see [§6](#6-json-api-versioned)); `application/json`; errors as `{"error": {"code": "slug_taken", "message": "…"}}` |
| Status codes | `200` OK, `201` created, `303` after form POST, `400` validation, `401` not signed in, `403` bad CSRF or origin, `404` not found or not allowed for the role (never `403`, [security §4.4](security.md#44-authorization)), `409` conflict, `413` too large, `421` wrong host, `422` invalid upload, `429` rate limited, `507` disk full (`disk_full`, JSON API only: an admin upload form answers `422` with the message), `503` unhealthy or another upload in progress |

## 3. Health

### `GET /healthz` (impl.)
Checks that the database answers and that the data disk takes a write (a 2-byte file in `DATA_DIR/tmp/`, removed at once), so a full or read-only disk shows as unhealthy. The version is given on the admin host (and the one host of `single` and `local` mode) only.

```json
200 {"status": "ok", "version": "0.4.0"}
503 {"status": "error", "reason": "database" | "disk", "version": "0.4.0"}
200 {"status": "ok"}   (public and pages hosts)
```

## 4. Public routes

| Method | Path | Description |
|--------|------|-------------|
| GET | `/` (impl.) | Home: the newest post as lead, then the list, 10 per page; the theme's `index.html` |
| GET | `/posts` (impl.) | The post list without the front page's lead post; the "Posts" menu item |
| GET | `/page/{n}` (impl.) | Next pages of the list. `/page/1` is a `301` to `/posts`; a page past the end or a non-numeric `n` is a 404 |
| GET | `/posts/{slug}` (impl.) | A published post. A text post goes through the theme's `post.html`; an HTML post too when its display mode is `embedded` (the frame markup is its `body_html`), or a bare full-screen page (a 40 px bar with the blog name and the post title, the frame filling the rest) when it is `fullscreen`. A page showing an HTML post gets its own CSP ([security §4.6](security.md#46-response-headers)). A draft, scheduled, trashed or unknown slug is a 404 |
| GET | `/about` (impl.) | The About page while it is published, through the theme's `about.html`, or `post.html` in a theme without it ([themes §5](themes.md#5-context-variables)). An HTML page is always embedded and gets the HTML post policy. The page has no button of the server's. While the page is a draft: the same 404 as any unknown path |
| GET | `/about/cv.pdf` (impl.) | Where the PDF was before it moved to the portfolio: `307` to where it is now, `no-store`; the themed 404 when readers cannot download it |
| GET | `/tags` (impl.) | All tags that have a published post, with counts |
| GET | `/tags/{slug}`, `/tags/{slug}/page/{n}` (impl.) | Published posts with a tag; `/tags/{slug}/page/1` is a `301` to `/tags/{slug}`; a tag with no published post is a 404 |
| GET | `/search?q=&page=` (impl.) | Full-text search over published posts; an empty query shows the form only; the first `q` wins when repeated, bytes that are not UTF-8 are replaced, and a `page` that is not a number is a themed 404; `Cache-Control: no-store`, never cached in memory |
| GET | `/feed.xml` (impl.) | RSS 2.0, the 20 newest published posts, dates in RFC 2822 UTC |
| GET | `/portfolio` (impl.) | The portfolio while it is published, as described for its own domain in [§1](#1-hosts), its files under `/p/`. With `PORTFOLIO_HOST` in `single` mode: `307` to the domain, `no-store`. The themed 404 while it is not published, and always in `split` mode |
| GET | `/portfolio/cv.pdf` (impl.) | Its PDF, with the headers of `/cv.pdf` in [§1](#1-hosts), or the `307` to that address when the page has its own domain; the themed 404 when readers cannot download it |
| GET | `/sitemap.xml` (impl.) | Home, tags, the About page while it is published, the portfolio while it is a page of the blog and in its menu, and published posts, `lastmod` in RFC 3339 UTC |
| GET | `/robots.txt` (impl.) | Allows everything except `/search` and `/preview/`, and points to the sitemap |
| GET | `/assets/{theme}/{hash8}/{path}` (impl.) | Theme assets (docs/themes.md §7): `Cache-Control: public, max-age=31536000, immutable`, `X-Content-Type-Options: nosniff` and a policy that blocks scripts; served from the active, the preview or the built-in theme; a wrong hash or unknown file is a 404 |
| GET | `/site-image/{kind}-{hash16}.{ext}` (impl.) | The blog's logo, page icon or cover (`kind` is `logo`, `icon` or `cover`, `hash16` the first 16 hex characters of the SHA-256 of the bytes); also on the admin host. `Cache-Control: public, max-age=31536000, immutable`, `X-Content-Type-Options: nosniff`; an old or unknown name is a plain 404 |
| GET | `/fonts/fonts.css`, `/fonts/{file}` (impl.) | The stylesheet of the blog's chosen fonts, and the embedded font files (WOFF2) with their licences (`OFL-<id>.txt`); also on the admin host, no session. `ETag` with `304`; `Cache-Control: public, max-age=31536000, immutable` when `?v=` is the current version, else `no-cache`; `X-Content-Type-Options: nosniff`. An unknown file name is a plain 404 |
| GET | `/media/{aa}/{sha256}.{ext}`, `/media/{aa}/{sha256}-{w}.webp` (impl.) | A stored image (library, editor and imported Markdown posts, metadata removed; [security §4.7](security.md#47-uploads-and-imports)) or one of its WebP variants (`w` 640, 1280 or 1920), served by the app on the public host, on the admin host (`split`, so the editor shows images by the same relative URL) and on the one host (`single`, `local`); never on the pages host. Only names of the exact form `^[0-9a-f]{2}/[0-9a-f]{64}(-(640\|1280\|1920)\.webp\|\.(png\|jpg\|gif\|webp))$` with `aa` equal to the first two characters of the hash; the file is read from `DATA_DIR/media/`, never the database. `200` with `Content-Type` (`image/png`, `image/jpeg`, `image/gif`, `image/webp`), `Content-Length`, `Cache-Control: public, max-age=31536000, immutable`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox` and `Accept-Ranges: none` (no Range support); `HEAD` gives the same headers. Anything else (unknown file, other name, other method) is a plain `404` with `Cache-Control: no-store` and the same two headers. Outside the page cache, the theme preview cookie, the session and the CSRF layers; a media URL is public whatever the status of the posts using it (the name is the hash of the bytes, so it cannot be guessed without them) |
| GET | `/preview/{token}` (impl.) | A post's newest text behind a signed link, 30 minutes at most; no session, answers on the public host only; any bad, expired or unknown token gets the same plain 404; `Cache-Control: no-store`, `X-Robots-Tag: noindex, nofollow`, `Referrer-Policy: no-referrer` and the preview CSP (no scripts; styles and fonts from `'self'`, images from `'self'`, `https:`, `http:` and `data:`; exact string in [security §4.6](security.md#46-response-headers)); rendered through the theme with the banner in the site language, never cached. An HTML post's preview frames a signed page preview URL (§4.1) of its current version, embedded or on the bare full-screen page as its display mode says; the policy then also allows that frame and, when embedded, the height listener |
| POST | `/color-scheme` (impl.) | The reader's light/dark button. Form: `scheme` (`light` or `dark`) and `back` (a path on this site, else `/`). `303` to `back` with the `fp_color_scheme` cookie; another `scheme` sets no cookie. No CSRF token ([security §4.3](security.md#43-csrf-and-request-origin)) |
| GET | `/preview/theme/{token}` (impl.) | Exchange a signed theme preview token (30 minutes at most) for the `fp_theme_preview` cookie on the public host and `303` to `/`; a bad, expired or unknown token is a plain 404. From then on that browser sees the whole public site in the previewed theme, with a banner, never cached ([themes §10](themes.md#10-uploading-installing-and-switching)) |
| GET | `/preview/theme/exit` (impl.) | Clears the cookie and `303` to `/` |

HTML posts appear in the lists, tag pages, search, the sitemap and the feed like text posts. Their excerpt (when they have no summary) and reading time come from the text of the entry page, read once at upload: the first 100 000 characters of text outside `script`, `style`, `noscript`, `template` and `title`. In the feed an HTML post has a `<description>` (summary or excerpt) and a link, but no `content:encoded`, since feed readers cannot run the page.

Every public HTML page (home, post, tags, search, 404) is rendered by the active theme ([themes](themes.md)) and carries the public `Content-Security-Policy` ([security §4.6](security.md#46-response-headers)); only the bare page of a full-screen HTML post and the portfolio are built by the server outside the theme. Pages, tag lists and feeds send `Cache-Control: no-cache` with an `ETag`; a matching `If-None-Match` gets `304`. `/search` and every 404 send `Cache-Control: no-store`. Rendered pages, tag pages and feeds are also kept in the in-memory page cache (key: host and path; paths with `%` are not cached) until a write clears it: any admin or API write that does not fail with a 4xx (a 5xx clears too, since the write may have committed), first-run setup, the scheduler, and the scheduler's first run in a new year in the site time zone (the footer year). Creating a draft, autosave, preview links, logout and the password, session and preference forms change no public page and keep the cache. In `local` mode, where any `Host` is answered, only the configured hosts, `localhost`, `127.0.0.1` and `[::1]` (any port) are stored. Canonical and `og:url` are left out of 404 pages and previews. Unknown paths get the theme's 404 page; unknown `/admin/…` paths get a 303 to the sign-in page when signed out and the localised admin 404 page when signed in (`/admin/` with a trailing slash is a 308 to `/admin`); unknown `/api` and `/preview` paths get a plain 404.

### 4.1 Pages routes (HTML post files)

`{base}` is empty on `PAGES_HOST` (`split`) and `/p` on the one host (`single`, `local`).

| Method | Path | Description |
|--------|------|-------------|
| GET | `{base}/{post_id}/v{n}/{path}` (impl.) | A file of version `n`. Served only when the post is published, not in the trash, and `n` is its current version: `Cache-Control: public, max-age=300` (a version never changes, but a post unpublished, trashed or rolled back must leave browser and CDN caches within 5 minutes). Anything else (draft, scheduled, trashed, an older version, unknown post or file) is a plain `404` with `no-store`. Queries are ignored |
| GET | `{base}/t/{token}/{path}` (impl.) | The same files behind a signed page preview token (30 minutes; names the post and the version): any version of a post that is not in the trash, `Cache-Control: no-store`, `X-Robots-Tag: noindex, nofollow`. A bad or expired token, or a trashed post, is a plain `404`; a preview left open past its 30 minutes stops loading the files it has not loaded yet |
| GET | `{base}/_featherpost/resize.js` (impl.) | The height script added to every served page; `Cache-Control: public, max-age=86400` |

Paths:

- An empty path (`…/v{n}/`) is the version's entry file; a path ending in `/` (`dir/`) serves `dir/index.html`. `/{post_id}/v{n}` (and `/t/{token}`) without the trailing slash is a `404`, not a redirect: relative links in the page would break there.
- The path is percent-decoded once and must name a stored file exactly. Empty, `.` and `..` segments, backslashes, NUL, and anything resolving outside the version folder (a link included) are a `404`.
- `n` is a plain positive number (`v2`; not `v02`, `V2` or `2`); `post_id` likewise.
- `Content-Type` comes from the extension (`text/html; charset=utf-8`, `text/css; charset=utf-8`, `text/javascript`, `image/png`, `application/wasm`, …; unknown: `application/octet-stream`). `.html`, `.htm`, `.css`, `.txt` and `.csv` are always sent as UTF-8, whatever a page's `<meta charset>` says, so bundles must be UTF-8. Every `.html`/`.htm` file gets `<script src="{base}/_featherpost/resize.js"></script>` inserted before its last `</body>` (any case), or appended when there is none; other files are sent byte for byte.
- Every response carries `Access-Control-Allow-Origin: *` (impl.): the sandbox gives a page the `null` origin, so its own `fetch('data.json')`, web fonts and `<script type="module">` are cross-origin requests to these routes ([security §4](security.md)).
- No HTTP Range support: files are always sent whole with `Accept-Ranges: none` (audio and video in a bundle play, but cannot be streamed from the middle).

Every pages response, `404`s and `405`s included, carries the isolation headers ([security §4.6](security.md#46-response-headers)): `Content-Security-Policy` (split: `sandbox allow-scripts allow-popups allow-forms; frame-ancestors https://{PUBLIC_HOST}`; single and local: `sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'self'`), `Referrer-Policy: no-referrer` and `X-Content-Type-Options: nosniff`. The portfolio's files have `allow-popups-to-escape-sandbox` in their sandbox as well, and in `split` mode the portfolio's own domain in `frame-ancestors` in place of the blog's (previews keep the blog's). Pages responses never go through the page cache, the theme preview cookie or the public CSP. Unknown paths below `{base}` are a plain `404`.

## 5. Admin routes

All under `/admin`. Require a session unless noted.

**Roles (impl.).** Every signed-in role reaches the dashboard, posts, import, images, statistics, notifications, the More page and Settings › Account and Admin appearance; services then check the permission and ownership of each object ([security §4.4](security.md#44-authorization)): an author gets `404` for someone else's post, image change or import, and for HTML post routes; an editor reaches every post and image, while an import session belongs to the user who uploaded it, whatever the role. Refusals are `404`, except an author's HTML import, which is refused with a `422` message on step 1 (or step 2 when the entry changes or the draft is confirmed). These routers are for administrators only and answer the admin `404` page to editors and authors before the body is read (route layer `require_perm`, then the service check):

| Routes | Permission |
|--------|------------|
| `/admin/blog…`, `/admin/settings/site`, `/admin/settings/logo…`, `/admin/settings/icon…`, `/admin/settings/cover…`, `/admin/themes…` | `BlogManage` |
| `/admin/storage…` | `StorageManage` |
| `/admin/settings/backup…` (Drive connect, callback, disconnect included), `/admin/backup/run` | `BackupManage` |
| `/admin/export` | `ExportDownload` |
| `/admin/settings/alerts…`, `/admin/settings/system` | `SettingsManage` |
| `/admin/settings/reset` | `SettingsManage`, then the service's own administrator check |
| `/admin/users…` | `UserManage` |
| `/admin/audit` | `AuditView` |
| `/admin/posts/html/new`, `/admin/posts/{id}/html/versions` (administrators and editors) | `HtmlPostUpload` |

The navigation, the phone More page and Settings list only what the account may open. `tests/roles.rs` holds the expected status of every admin and API route for each role.

| Path | Methods | Description |
|------|---------|-------------|
| `/admin` (impl.) | GET | Dashboard: post counts by status and in the trash, each linking to its tab of the post list, next scheduled post, views of the last 7 days, five recent posts |
| `/admin/setup?token=` (impl.) | GET, POST | First-run setup; one-time token printed in the logs while no account exists; no session; 404 otherwise |
| `/admin/login` (impl.) | GET, POST | Password sign-in, no session; failures answer 200 with one generic message, a locked client or username gets 429 |
| `/admin/logout` (impl.) | POST | Sign-out |
| `/admin/more` (impl.) | GET | Mobile "More" menu: account, other sections, sign-out |
| `/admin/stats` (impl.) | GET | Page views of the last 30 days and the 30 before: number cards, a daily line chart, most read posts, referrers; an author sees their own posts and no referrers |
| `/admin/posts/{id}/stats` (impl.) | GET | Page views of one post since it was published, with its daily line chart. A post has statistics once it was published (an unpublished post keeps them, so does one in the trash) or when it has views; 404 for a scheduled post, a post never published and without views, the About page, and another author's post |
| `/admin/settings`, `/admin/settings/{account\|appearance}` (impl.) | GET | Settings, one section at a time (the index shows the list of sections on phones and Account on wide screens); `?saved=username\|password\|sessions\|preferences\|google_linked\|google_unlinked` and `?error=google_taken\|google_already_linked` show a notice; an unknown section is `404` |
| `/admin/blog`, `/admin/blog/{info\|about\|logo\|theme\|fonts}` (impl.) | GET | Blog, one section at a time: Blog info, About (while there is no page: step 1, the drop zone of the import and "Write it here"; then its status, content and "Delete page"; `?delete` draws the confirmation of "Delete page" over the section), Logo, icon and cover, Theme, Fonts (the index shows Blog info on wide screens); `?saved=site\|logo\|icon\|cover\|logo_removed\|icon_removed\|cover_removed\|cover_position\|fonts`, for About `replaced\|cancelled\|published\|unpublished\|deleted\|delete_changed` (and the theme notices, `?saved=…&theme=…`) shows a notice; an unknown section is `404` |
| `/admin/blog/fonts` (impl.) | POST | `_csrf`, `heading`, `body` (a catalog family name; empty for the theme's own font) and `scale` (`small`, `normal` or `large`). `303` to `/admin/blog/fonts?saved=fonts`; a value outside the catalog is `422` with the section and the reason. Audited as `settings.fonts` |
| `/admin/blog/about/write` (impl.) | POST | Starts the About page with an empty draft and opens its editor (`303` to `/admin/posts/{id}/edit`); the same post when there is a page already |
| `/admin/blog/about/publish`, `/admin/blog/about/unpublish` (impl.) | POST | Publishes or takes down the page; `303` to `/admin/blog/about?saved=published\|unpublished`, without `saved` when the page already was in that state. Publishing without a title is `422` with the section and the reason. `404` while there is no page |
| `/admin/blog/about/preview` (impl.) | POST | `303` to a signed preview link of the page (as for a post, `/admin/posts/{id}/preview`); `404` while there is no page |
| `/admin/blog/about/delete` (impl.) | POST | `_csrf`, `page` (the ID of the post the section showed as the page). Moves the page to the trash as a draft (restoring it makes an ordinary post), clears the page cache and audits `about.deleted`; `303` to `/admin/blog/about?saved=deleted`, also when there is no page any more. When another page took its place, or `page` is missing, nothing changes: `303` to `?saved=delete_changed`. A GET is `303` to the section |
| `/admin/portfolio` (impl.) | GET | The portfolio, for those with `BlogManage` (else `404`), like every address below it: without a page the import's drop zone; then its status and content, the address readers open it at, the two links with the blog, the PDF and "Delete page". `?delete` draws the confirmation over the screen. `?saved=replaced\|cancelled\|published\|unpublished\|deleted\|changed\|links\|pdf\|pdf_removed\|pdf_confirmed\|pdf_changed\|pdf_label` shows a notice, in its card where it has one. The content is uploaded with `/admin/import?target=portfolio` |
| `/admin/portfolio/publish`, `/admin/portfolio/unpublish`, `/admin/portfolio/preview` (impl.) | POST | As for the About page; back to `/admin/portfolio`. Publish and unpublish also take `page` (the post the screen showed): another page in its place changes nothing, `303` to `?saved=changed`. In `split` mode publishing without `PORTFOLIO_HOST` is a `422` with the reason (`error.portfolio_no_host`), here and on `/admin/posts/{id}/html` |
| `/admin/portfolio/delete` (impl.) | POST | `_csrf`, `page` (the ID of the post the screen showed as the page). Moves the page to the trash as a draft (restoring it makes an ordinary HTML post), removes the PDF for good and audits `portfolio.deleted`; `303` to `?saved=deleted`. When another page took its place, or the PDF is not the one named in `pdf` (its hash, empty for none), nothing changes: `303` to `?saved=changed` |
| `/admin/portfolio/links` (impl.) | POST | `_csrf`, `page`, and `to_blog`, `in_menu` for each switch that is on. Audits `portfolio.links_changed`; `303` to `?saved=links#links`, or `?saved=changed` as above |
| `/admin/portfolio/pdf` (impl.) | POST | `multipart/form-data`: `_csrf`, then `file`. Stores or replaces the PDF ([security.md](security.md) §4.7); body limit 11 MiB (past 10 MiB the rest is read and dropped, then the `422`). `303` to `/admin/portfolio?saved=pdf#cv-pdf`; `422` with the screen and the reason in the PDF card (not a PDF, over 10 MB, nothing sent, disk almost full), the stored PDF kept |
| `/admin/portfolio/pdf/label` (impl.) | POST | `_csrf`, `label`. The download button's text: spaces trimmed and runs of them made one, empty for the default ("Download CV (PDF)"). Audits `portfolio.pdf_label` and clears the page cache when it changes; `303` to `/admin/portfolio?saved=pdf_label#cv-pdf`. More than 40 characters (`error.cv_label_too_long`) or a control character (`error.cv_label_invalid`) is a `422`: the screen again with the reason and the typed text in the PDF card. The text outlives a removed or replaced PDF; deleting the page forgets it. A GET is `303` to the screen |
| `/admin/portfolio/pdf/remove`, `/admin/portfolio/pdf/confirm` (impl.) | POST | `_csrf`, `pdf` (the hash of the PDF the page showed) and, for `confirm`, `changed_at` (the content's change stamp it showed). Removes the PDF, or notes that it is still right after the content changed; `303` to `/admin/portfolio?saved=pdf_removed\|pdf_confirmed#cv-pdf`. When the PDF or the page changed since (another tab), or a field is missing, nothing changes: `303` to `?saved=pdf_changed#cv-pdf`, a notice in the PDF card (removing when there is no PDF any more is still `pdf_removed`). A GET on the addresses that can answer `422` (`publish`, `pdf`, `pdf/label`) is `303` to the screen |
| `/admin/settings/username`, `/admin/settings/password`, `/admin/settings/sessions`, `/admin/settings/preferences`, `/admin/settings/site` (impl.) | POST | Change username (current password required; unique ignoring case), change password (other sessions end), sign out other devices, admin language and colour mode, site title, description, language (`en` or `vi`) and time zone (IANA name). Account forms answer `303` to `/admin/settings/account?saved=…`, preferences to `/admin/settings/appearance?saved=preferences`, the site form to `/admin/blog/info?saved=site`. A GET on these addresses is `303` to the matching section |
| `/admin/settings/logo`, `/admin/settings/icon`, `/admin/settings/cover` (impl.) | POST | `multipart/form-data`: `_csrf`, then `file`. Sets the blog's logo, page icon or cover (rules in [security.md](security.md) §4.7); `303` to `/admin/blog/logo?saved=logo\|icon\|cover` (the cover with `#cover`), `422` with the Logo, icon and cover section and a message naming the file when the image is refused, `403` without a valid token |
| `/admin/settings/logo/remove`, `/admin/settings/icon/remove`, `/admin/settings/cover/remove` (impl.) | POST | Removes the logo (the header shows the name only), the own icon (the theme's icon comes back) or the cover (the front page has no image at the top); `303` to `/admin/blog/logo?saved=logo_removed\|icon_removed\|cover_removed` |
| `/admin/settings/cover/position` (impl.) | POST | `_csrf`, `position` (`top`, `center` or `bottom`): which part of the cover stays in view when a frame crops it; kept when the cover is replaced or removed. `303` to `/admin/blog/logo?saved=cover_position#cover`; any other value is `400` |
| `/admin/assets/{name}` (impl.) | GET | Embedded admin CSS, scripts and fonts; no session. The only place admin pages load scripts from |
| `/admin/invite/{token}` (impl.) | GET | Public invite page, no session: the role, "Lời mời này dành cho <email>…" and one button "Tiếp tục với Google" (no password form; a blog without a usable Google client says so). An unknown, used, revoked or expired link is the same "no longer valid" page with `404`; an email-less (older) invite shows the invite page with `200` and the out-of-date notice ("Lời mời này đã cũ…"), without the button. `Referrer-Policy: same-origin` (not `no-referrer`: Chrome would send `Origin: null` on the form POST), `Cache-Control: no-store`; the token never appears in request logs |
| `/admin/invite/{token}/google` (impl.) | POST | Starts the `invite` flow (CSRF token): sets the flow cookie and `303`s to Google. The cookie holds the invite's row id, never the token. Counts against the sign-in rate limiter (`429` while locked) |
| `/admin/invite/resume` (impl.) | GET, POST | First-time setup after Google confirmed the invited address, valid while the signed setup cookie (`SameSite=Lax`, path `/admin/invite/`, 10 minutes) and its invite are live: display name (prefilled from Google), username (suggested), password twice. POST creates the account with the invite's role and the Google link, uses up the invite, signs the person in (the browser's previous session ends) and `303`s to `/admin`; field errors `422` keep the cookie and do not count against the rate limiter. No cookie or a dead invite: the "no longer valid" page. After a refused or cancelled invite flow the callback redirects here with the Google notice cookie: the invite's page is shown once with the reason (`403`) or as it was (Cancel), and the notice is cleared |
| `/admin/reset/{token}` (impl.) | GET, POST | Public password reset page, same rules: new password twice; POST sets it, ends every session of the account, uses up the link and answers `200` with a page pointing to sign-in. A locked account's link is dead |
| `/admin/auth/google` (impl.) | POST | Starts the `signin` flow (CSRF token, optional safe `next`): sets the signed flow cookie (`HttpOnly`, `SameSite=Lax`, path `/admin/auth/google`, 10 minutes) and `303`s to Google (`openid email profile`, PKCE S256, `state`, `nonce`); a locked IP gets `429`. A GET goes back to the sign-in page. Without a usable Google client the button is not shown |
| `/admin/auth/google/callback` (impl.) | GET | Google's one return for the purposes `signin`, `invite` and `link`: reads and deletes the flow cookie, compares `state`, exchanges the code, checks `iss`, `aud`, `exp`, `nonce`, `sub`, `email_verified`, then acts on the purpose. A refusal is never shown at the callback's address (which holds `code` and `state`): it `303`s with a signed notice cookie (`fp_google_notice`, `HttpOnly`, `SameSite=Lax`, path `/admin/`, 60 seconds; the service's refusal code, the Google address and, for an invite, its row id, never the token) to `/admin/login` (unlinked or locked, `403`, keeping `next`) or `/admin/invite/resume` (the invite's page with the reason); the page shows it once and clears it. Any other failure is the same generic page; Cancel at Google returns to where the flow began. `no-store`, `Referrer-Policy: same-origin`; a locked IP (sign-in rate limiter, per client IP) gets `429` before the code is exchanged. A refusal counts against the limiter only after the flow cookie verified and its `state` matched; a missing, invalid or expired cookie or a `state` mismatch gets the generic `400` page and counts nothing |
| `/admin/auth/google/invite` (impl.) | POST | Retry an invite with another Google account (`prompt=select_account`), carrying the signed 10-minute value of the failed attempt; `303` to Google, `429` while the IP is locked |
| `/admin/settings/account/google/link`, `/admin/settings/account/google/unlink` (impl.) | POST | Settings › Account, after the current password (`current_password`; a wrong one gets `422`, too many `429`): start linking the signed-in person's Google account (the `link` purpose; one Google account per person, and one `sub` per blog account; `429` while the IP is locked), and unlink it (`303` to `?saved=google_unlinked`, or to the account page without a notice when nothing was linked). Audited; other sessions are kept. A GET goes back to the account page |
| `/admin/posts?status=&q=&author=&tag=&page=` (impl.) | GET | Post list with status tabs, search, filters and paging (20 per page; a page past the end shows the last page); `status` is `all`, `published`, `draft`, `scheduled`, `html` or `trash`, `author` is `mine` or an account ID (anything else shows everybody's posts; an author only ever sees their own), `tag` is a tag's slug (an unknown one is dropped); `notice=` (`trashed`, `restored`, `purged`, `in_trash`, `not_in_trash`) and `post=` show a notice with Undo. HTML posts carry an "HTML" chip and link to their own page |
| `/admin/posts/new` (impl.) | GET | Empty editor |
| `/admin/posts` (impl.) | POST | Create a draft from the editor form; the post and its first save are stored together, so a rejected form (422) stores nothing |
| `/admin/posts/{id}/edit` (impl.) | GET | Editor (TipTap) with its own CSP, see [security §4.6](security.md#46-response-headers). For an HTML post: `303` to `/admin/posts/{id}/html`. `?saved=imported&stored=N&missing=M` (numbers of at most 7 digits, up to 1 000 000; anything else shows nothing) shows the import notice |
| `/admin/posts/{id}` (impl.) | POST | Editor form; field `action` is `save`, `publish`, `schedule`, `unschedule` or `unpublish`; `cover_media_id` is the cover's image ID (empty: none; an ID not in the library: `422` with the message by the field); `cover_loaded` is the cover the page was loaded with: when sent, the cover changes only if `cover_media_id` differs from it, so a tab left open keeps a cover set elsewhere. The form body limit is 3 x 2 MiB + 64 KiB (other forms: 64 KiB). 404 for an HTML post |
| `/admin/posts/{id}/cover` (impl.) | POST | Set the cover (`media_id`; empty removes it) from the library's choose page (`/admin/media?pick=post:{id}`, where each image is this form; works without JavaScript); `303` to `/admin/posts/{id}/edit?saved=cover`, or `/admin/posts/{id}/html?saved=cover` for an HTML post; a post in the trash is not changed and goes to `/admin/posts/{id}/edit` (which says it is in the trash). An unknown image: `422`. Audited as `post.meta_saved` with `cover_media_id`, as is a cover change saved with the editor |
| `/admin/posts/{id}/revisions?rev=` (impl.) | GET | Revision history; `rev` shows one revision (default and non-numeric `rev`: the current revision; an unknown number: 404). 404 for an HTML post (it has versions, not revisions) |
| `/admin/posts/{id}/revisions/{rev}/restore` (impl.) | POST | Restore an older revision, then open the editor (`?saved=restored`); the current revision changes nothing (`?notice=already_current`) |
| `/admin/posts/{id}/trash` (impl.) | POST | Move to the trash; 303 to `/admin/posts?notice=trashed&post={id}`, or back to the list page the request came from, keeping its query |
| `/admin/posts/{id}/restore` (impl.) | POST | Restore from the trash; `303` to the post list of the same-origin `Referer` (Undo returns to the list the post was trashed from) with `notice=restored`, else to the trash tab |
| `/admin/posts/{id}/purge` (impl.) | GET, POST | Confirmation page, then permanent delete (only for posts in the trash); for an HTML post its files (`pages/<id>/`) are removed after the database commit; stored images no other post uses (in any revision) lose their `media` row in the same transaction and their file after it, unless a row names the file again by then |
| `/admin/posts/{id}/preview` (impl.) | POST | Issue a signed link; 303 to the public host's `/preview/{token}`. For an HTML post the preview frames a signed page preview URL of its current version, in its display mode |
| `/admin/posts/html/new` (impl.) | GET, POST | Upload form for a new HTML post; `multipart/form-data`: `_csrf`, then `file` (a `.html`/`.htm` page of at most 10 MiB, or a `.zip` of at most 100 MiB whose `.html`/`.htm` files are at most 10 MiB each; body limit 101 MiB). One heavy upload (this route, `/admin/posts/{id}/html/versions`, a theme upload or an import step) runs at a time, app-wide; a second one waits for the first for up to 30 s, then answers `503`. Creates a draft with version 1 and `303` to `/admin/posts/{id}/html?saved=created`; a refused upload is a `422` with the reason and stores nothing. Bundle rules in [security §4.9](security.md#49-html-posts) |
| `/admin/posts/{id}/html` (impl.) | GET | The HTML post page: details (title, slug, tags, description), display mode (`embedded` or `fullscreen`), status card, versions table and the files skipped in the current version. A trashed post shows a notice with Restore and a read-only form. 404 for a text post or an unknown id |
| `/admin/posts/{id}/html` (impl.) | POST | Saves the details and display mode, then applies `action` (`save`, `publish`, `schedule`, `unschedule`, `unpublish`; the same `?saved=` and `?notice=` values as the editor). Field errors: `422` with inline messages and the submitted values, nothing stored; an unknown action or mode: `400` |
| `/admin/posts/{id}/html/versions` (impl.) | POST | Multipart upload of a new version (same rules as a new post); it becomes current; `303` to `?saved=version`, a refused file `422` with the message in the versions card |
| `/admin/posts/{id}/html/versions/{n}/current` (impl.) | POST | Make version `n` current again (rollback; no version is ever deleted); `303` to `?saved=rolled_back`, the current version to `?notice=already_current`, an unknown version 404 |
| `/admin/import` (impl.) | GET | Step 1: drop zone (a file, several files or a folder on desktop; files or a `.zip` on phones), the unfinished imports of the signed-in user (open, cancel; one for the About page or the portfolio is labelled) and `?notice=cancelled`. Works without JavaScript for one file. `?target=about` and `?target=portfolio`: the same step for the content of the About page or the portfolio (HTML only); needs `BlogManage`, else `404` |
| `/admin/import` (impl.) | POST | `multipart/form-data`: `_csrf`, optional `skipped` (paths the browser left out, at most 2 000 lines and 64 KiB), optional `target` (`about` or `portfolio`: the content is for that page, needs `BlogManage`, else `404`; `?target=` on the URL does the same, so a refusal shows the right step 1), then `file`: a `.md`/`.markdown`/`.html`/`.htm` file or a `.zip` (folders and several files are zipped in the browser first; a second `file` field is refused with `422`, never dropped) of at most 100 MiB; body limit 101 MiB (past the cap the rest is read and dropped, then the `422`). Streamed to a new import session on disk, then analysed. `303` to `/admin/import/{id}`; a refused upload is a `422` on step 1 with the reason (a `.pdf` for the About page or the portfolio: its own message, saying a CV goes in the PDF card of Portfolio; for the portfolio also a Markdown file and a zip without an HTML page; `.docx`, a single image, no entry, an `.md` over 512 KiB, more than 500 images, a bad zip, M8's HTML rules, an HTML file or entry from an author: not allowed for their role) and leaves no session. One heavy upload (theme, HTML post, import, add images, confirm) runs at a time, app-wide; the next waits before its body is read, for up to 30 s, then answers `503`. A user keeps at most 3 unfinished imports (a new upload removes the oldest), and they expire after 24 hours |
| `/admin/import/{id}` (impl.) | GET | Step 2, the report: kind, entry file (changeable), draft title, counts (images matched, missing, external; files skipped), one row per image reference with its result, missing images with the add form, warnings (cut title or tags, dates, slug), a note listing JPEGs with a GPS location (removed when they are stored), skipped files, front matter used and ignored, other Markdown files, external and removed links; for HTML, the entry page, missing local files and external resources. `id` is 32 lowercase hex; a malformed, unknown, expired or other user's id is the import `404` page. A confirmed session `303`s to its post, or to `/admin/blog/about` or `/admin/portfolio`. For the About page and the portfolio (the session keeps the target) the page also gives the title the page will have, says when the page is published (the new content goes live on confirm) and when the current page is of the other kind and moves to the trash, and lists the slug, tags and date as ignored; every step of such a session needs `BlogManage` at that moment, else `404` |
| `/admin/import/{id}/entry` (impl.) | POST | Field `entry`: choose another candidate (may switch the kind); `303` back; not a candidate `400`; refused `422` on step 2 |
| `/admin/import/{id}/files` (impl.) | POST | Add missing images: multipart `_csrf`, then `file` (an image or a `.zip` of images; several are zipped in the browser); each image whose name matches one missing reference, or one file whose check failed (invalid or too large), ignoring case, is placed there (replacing the failed file); others are listed as not used. `303` back; refused `422` on step 2; an HTML session or a confirmed one `303`s to the report |
| `/admin/import/{id}/confirm` (impl.) | POST | Step 3: create the draft (Markdown: images stored, then post, references and audit in one transaction; HTML: M8's create with the chosen entry). `303` to `/admin/posts/{post_id}/edit?saved=imported&stored=N&missing=M` or `/admin/posts/{post_id}/html?saved=imported`. For the About page: the page gets a new revision or HTML version, or a new page takes its place when the kind differs; its status and date stay, the page cache is cleared, `303` to `/admin/blog/about?saved=replaced`. The portfolio, always HTML, gets a new version, or its first; `303` to `/admin/portfolio?saved=replaced`. A refusal, or details the draft cannot take, is a `422` on step 2 with the message. Idempotent: a repeat (double click, back button) goes to the same post. Runs to the end even when the client disconnects |
| `/admin/import/{id}/cancel` (impl.) | POST | Delete the session at once (it waits for a running upload of the slot); `303` to `/admin/import?notice=cancelled`, or to `/admin/blog/about?saved=cancelled` or `/admin/portfolio?saved=cancelled` for those pages |
| `/admin/media` (impl.) | GET | Images library: `?filter=all\|used\|unused&q=&page=&id=` (unknown values show the default), 60 per page, newest first; `q` matches the file name and alt text; `id` opens an image's details (size, dimensions, variants made, alt text form, the posts using it that the user may open (10, then "and N more"; only a line that it is in use when they may open none, and a line that it is also used elsewhere when they may open some but not all), the path and copy link, delete). `?pick=post:{id}` is the cover choice for that post: each image is a form posting to `/admin/posts/{id}/cover`. Works without JavaScript |
| `/admin/media` (impl.) | POST | Upload: multipart `_csrf`, then one or more `file` fields (each PNG, JPEG, GIF or WebP, at most 20 MiB; request body at most 101 MiB) under the one heavy-upload slot. All stored: `303` to `?id=` of the last one (or back to the cover choice). Some refused: `200` with the page listing each refused file and why (the others are kept); all refused: `422` |
| `/admin/media/{id}` (impl.) | POST | Save the alt text (`alt`, trimmed, at most 300 characters, empty allowed); `303` to `?id={id}&saved=alt`; too long: `422` with the message |
| `/admin/media/{id}/delete` (impl.) | GET, POST | Confirmation page, or the posts that use the image; `POST` deletes the row, the original and its variants and `303`s to `/admin/media?deleted=1`. An image used by any revision of any post (trashed posts included) or as a cover is not deleted: `409` with the page listing those posts; when the user may open none of them, GET and the `409` say only that it is used somewhere they cannot open, and when they may open some, the list adds that it is also used elsewhere |
| `/admin/themes` (impl.) | GET | `303` to `/admin/blog/theme`, query kept. That section lists the installed themes (the built-in one first), the upload form and the options of the active theme; a warning when the active theme failed to load at startup |
| `/admin/themes/upload` (impl.) | POST | Multipart `.zip` (at most 20 MiB; `_csrf` field before the file); checked, installed inactive; `303` back with a message (`?saved=installed&theme=…`, plus `&warn=` and the codes of the upload warnings, such as `no_screenshot,no_license,no_readme`, which the page lists), or the reason it was refused |
| `/admin/themes/{key}/activate`, `/preview`, `/delete` (impl.) | POST | `key` is `default` or `name@version`. Activate (also rolls back to an older version), preview (`303` to the public host's `/preview/theme/{token}`), delete (not the active or built-in theme) |
| `/admin/themes/options` (impl.) | POST | Save the options of the active theme (`theme_options.<name>`) |
| `/admin/themes/{key}/screenshot.png` (impl.) | GET | The theme's optional `assets/screenshot.png`, `nosniff`; 404 when it has none |
| `/admin/themes/{key}/download` (impl.) | GET | The installed theme as `<name>-<version>.zip` (`Content-Disposition: attachment`, `no-store`), in the layout `fpost-theme pack` writes, so the same files give the same bytes; the built-in theme comes as `default-copy-<version>.zip` with its name changed to `default-copy`, so it can be uploaded as it is. `404` for a key that is not installed. Not audited: nothing changes |
| `/admin/themes/store` (impl.) | GET | The theme store ([decision 114](decisions.md)): the project's themes with their state on this blog (install, update, installed, active, needs a newer Featherpost, withdrawn). Reads the signed index when the one in memory is over an hour old; when that fails, the last one with a notice, or only the reason. This route and the three below are `404` with `THEME_STORE=off` |
| `/admin/themes/store/refresh` (impl.) | POST | Read the index now; `303` to the store, or the page with the reason it failed |
| `/admin/themes/store/{name}/install` (impl.) | POST | Download the newest version this server can run, check its SHA-256 and install it as an upload, inactive. `303` to `/admin/blog/theme?saved=installed&theme=…`; refused: `422` with the store page and the reason; a name with nothing to install: `404` |
| `/admin/themes/store/{name}/screenshot.png` (impl.) | GET | The theme's picture, fetched from the store and checked by the server, so the browser asks only the blog. `nosniff`; `private, immutable` with the right `?v=` |
| `/admin/storage` (impl.) | GET | Disk level, usage bar by part, the seven tools and the current or last run |
| `/admin/storage/{tool}` (impl.) | GET, POST | `tool` is `largest`, `unused-images`, `trash`, `revisions`, `recompress`, `orphans` or `vacuum`. GET shows the preview; POST starts a run on the ticked items (repeated `item` fields) and redirects to the Storage page; `409` when a cleanup or a backup is already running; `422` when nothing valid is ticked (at most 5,000 items) or the database cannot be compacted (over 1 GB, or not enough free disk); `largest` only shows a list, so its POST is `404` |
| `/admin/storage/run` (impl.) | GET | The run the page shows, as JSON (`null` when none); the page polls it |
| `/admin/settings/backup` (impl.) | GET, POST | Settings › Backup: destination (Google Drive or S3, each shown only when set up), schedule (every 1, 6, 12 or 24 hours, start time), how many backups to keep (7, 14, 30, 60, 90), the encryption status (the passphrase itself is never shown) |
| `/admin/settings/backup/drive/connect` (impl.) | POST | Starts Google's OAuth flow (`drive.file`, offline access, PKCE, a signed 10-minute state cookie) and redirects to Google. Needs `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET`; in `local` mode only on a loopback host (`localhost`, `127.0.0.1` or `[::1]`; Google itself accepts plain `http` redirects only to `localhost` and `127.0.0.1`) |
| `/admin/settings/backup/drive/callback` (impl.) | GET | Google's return: checks the state and the admin session, exchanges the code, finds or creates the "Featherpost backup" folder, writes `DATA_DIR/secrets/drive.json` and redirects to Settings › Backup |
| `/admin/settings/backup/drive/disconnect` (impl.) | POST | Revokes the token at Google (a failure is ignored), deletes `drive.json`; backups already on Drive stay |
| `/admin/backup/run` (impl.) | GET, POST | POST: back up now (a run in progress is refused, not queued). GET: `{running, bytes_sent, started_at, kind}` as JSON, which the Storage page's progress line polls; `kind` is the running run's kind (`scheduled`, `manual`, `restore_check` or `export`), `null` when no run has started |
| `/admin/export` (impl.) | GET, POST | Download a full copy. GET: the page (reached from the Backup card on Storage; no link in Settings), `?notice=busy` when a backup or cleanup holds the turn. POST: current password (rate limited like the account forms; a wrong one shows the page again), then a streamed `application/zip` named `featherpost-<stamp>.zip`, `Cache-Control: no-store`. Audited as `backup.export`. A failed or cancelled run aborts the body, so the browser shows a failed download |
| `/admin/storage/backups` (impl.) | GET | Backup history, the runs of the last 90 days, paged (`?page=`) |
| `/admin/notifications`, `/admin/notifications/{id}/read`, `/admin/notifications/read-all` (impl.) | GET, POST | Notification centre (30 per page); POST marks one (then opens what it is about) or all as read |
| `/admin/settings/alerts`, `/admin/settings/alerts/test` (impl.) | GET, POST | Alert channels and recipients; test send |
| `/admin/settings/system` (impl.) | GET, POST | Version and the optional daily update check |
| `/admin/settings/reset` (impl.) | GET, POST | Administrators only; other roles get the admin `404`. GET: the confirm page (what is cleared and kept with counts, the backup gate: ready, needs a backup with "Back up now", or no usable backup with a link to the export); `?notice=` (`started`, `too_soon`, `busy`, `no_destination`) shows what "Back up now" did, which returns here through `/admin/backup/run` with `return_to=/admin/settings/reset`, and the page drops it from the address when it reloads after the run. POST: `_csrf`, `title` (the confirmation word: the blog name in capitals without accents, spaces or punctuation, `RESET` when nothing is left; exact, spaces included). Clears the settings and test traces in one transaction and audits `site.reset`; `303` to `/admin/settings/system?saved=reset`. A running backup or cleanup, a backup that does not cover the current state (`error.reset_needs_backup`) or a wrong word (`error.reset_title`) is a `422`: the page again with the reason |
| `/admin/users` (impl.) | GET | Members (administrators only): accounts with role, last sign-in and status, pending invites (email, role, created, expiry; never the link), a Google mark per person and what each role may do. `?done=` shows a notice after an action, `?error=self\|last_admin\|locked\|invite_old\|google_self` the reason one was refused |
| `/admin/users/{id}` (impl.) | GET | One person's sheet over the list (the phone layout; also the page without JavaScript): role cards, reset link, sign out, lock or unlock. `?confirm=lock` and `?confirm=unlink` ask once more before locking or unlinking Google (the row menu and the sheet link here; asking changes nothing) |
| `/admin/users/invite` (impl.) | GET, POST | The invite dialog; POST (`email`, `role` = `admin`\|`editor`\|`author`) makes an invite link valid 48 hours bound to that email and answers `200` with the link shown once (`Cache-Control: no-store`); field errors `422` (an address that already has an account or a pending invite is refused); without a usable Google client the dialog is disabled |
| `/admin/users/{id}/google/unlink` (impl.) | POST | Administrators: remove a person's Google link and end all of that person's sessions (they keep their password); refused on your own account; audited |
| `/admin/users/invites/{id}/renew`, `/admin/users/invites/{id}/revoke` (impl.) | POST | Renew: revoke the invite and make a new link with the same email and role, shown once (`200`); an invite without an email cannot be renewed. Revoke: `303` to the list. A used or revoked invite is `404` |
| `/admin/users/{id}/role` (impl.) | POST | `role`: change someone else's role; every session of theirs ends; demoting an administrator revokes the links they made. `303` to the list; yourself or the last active administrator: `303` with `?error=` |
| `/admin/users/{id}/lock`, `/admin/users/{id}/unlock` (impl.) | POST | Lock (cannot sign in, every session ends, unused links they made and their reset links revoked; not yourself, not the last active administrator) or unlock; `303` to the list |
| `/admin/users/{id}/sessions` (impl.) | POST | Sign out every device of someone else; `303` to the list |
| `/admin/users/{id}/reset-link` (impl.) | POST | Make a password reset link valid 1 hour (older unused reset links of the account stop working), shown once (`200`, `no-store`); a locked account: `303` with `?error=locked` |
| `/admin/users/invites/{id}/email`, `/admin/users/{id}/reset-link/email` (impl.) | POST | "Send by email" (only when SMTP is configured, otherwise `404`): `token` (the link just shown) and `to` (reset links only; an invite always goes to the address it is bound to); the address is not stored, the audit row records only that an email went. `200` with the dialog again, `422` when the address is invalid or sending failed; a dead link `404` |
| `/admin/audit` (impl.) | GET | Audit log, administrators only (`AuditView`): `?kind=` (`failed`: actions ending in `_failed`; `login`, `posts`, `media`, `blog`, `about`, `users`, `settings`; anything else is every row), `?who=` (an account id, or `cli` for the `fpost` commands), `?page=` (50 rows a page, newest first, "Newer"/"Older"). Rows are grouped by day in the site's time zone, which the line under the title names, since the rest of the admin shows the browser's; each says what happened in the admin's language (an unknown action shows its code) and links to what it was done to as it is now (a post, a trashed post to the trash, an image, a theme, an account, an invite link, a Blog or Settings section). Its own item in the menu (under More on phones), also reachable from the "audit log" mentions in Blog, Settings, Members and the recompress tool, which link only for administrators |

Admin errors (400, 403, 404, 409, 500) render a localised page with the same status code (a 409 for an action the About page refuses, such as the trash from a tab opened before the post became the page, says so and links to Blog › About); unknown `/admin/…` paths answer 404 (after the sign-in redirect), and so does a route the signed-in role may not use. Forms, the JSON API and assets keep their own error bodies.

Every non-GET admin request must carry an `Origin` (or `Referer`) of the same host and a `_csrf` form field equal to the CSRF cookie; otherwise 403. Without a session, requests redirect (303) to `/admin/login?next=…`: GET returns to the same page, other methods to the same-origin `Referer` page. `next` is followed only when it is `/admin`, `/admin/…` or `/admin?…` in printable ASCII with no `.`/`..` segment.

## 6. JSON API (versioned)

HTML pages, feeds, `/healthz` and form posts are **not** versioned: browsers follow whatever the server renders. Every endpoint that accepts or returns JSON lives under a version prefix, including the ones used only by the admin JavaScript.

Two exceptions are status reads of an admin page, not contracts: `GET /admin/storage/run` and `GET /admin/backup/run` answer the JSON their own page polls (rendered by the same server version, behind the admin session and its permission), may change with the page, and are not for other clients. Anything another program should rely on goes under `/api/v{N}/`.

### 6.1 Naming

- Path: `/api/v{N}/<resource>[/{id}[/<action>]]`, where `N` is a positive integer: `/api/v1/posts/42/autosave`. Only the major version appears in the path; there is no `v1.1`.
- Resources are plural `snake_case` nouns, the same names as the service and repo modules (`posts`, `media`, `tags`). Actions that are not CRUD are a verb segment after the ID: `…/publish`, `…/autosave`.
- JSON fields are `snake_case`. Dates are RFC 3339 strings in UTC. IDs are integers.
- Every response carries `API-Version: {N}`.

### 6.2 Hosts and authentication

| Mode | Served on |
|------|-----------|
| `split` | `ADMIN_HOST/api/v{N}/…` |
| `single`, `local` | `PUBLIC_HOST/api/v{N}/…` (routed with the admin router) |

v1 is authenticated by the admin session cookie and therefore needs a CSRF token for every state-changing request, exactly like forms. Token authentication for scripts and integrations is planned; it will be added inside the current version because it does not change existing contracts. A public read-only API, if one is added, uses the same scheme under `PUBLIC_HOST/api/v{N}/public/…`.

### 6.3 v1 endpoints

| Method | Path | Description |
|--------|------|-------------|
| POST | `/api/v1/posts` (impl.) | Create an empty draft; 201 `{"id": 42, "edit_url": "/admin/posts/42/edit", "revision_id": 7}` (`revision_id`: its current revision) |
| POST | `/api/v1/posts/{id}/autosave` (impl.) | Autosave draft (overwrites the autosave revision); body `{"title", "content_json"}`; 200 `{"saved_at": "<RFC 3339 UTC>"}`. 404 `not_found` for an HTML post |
| POST | `/api/v1/media` (impl.) | Image upload from the editor: `multipart/form-data` with exactly one `file` field (more than one, or none, is `400 bad_request`); same checks as the library (PNG, JPEG, GIF, WebP by bytes, at most 20 MiB, never SVG); the same bytes again give the existing record. `201` with a media item. The request body limit of this route is 21 MiB |
| GET | `/api/v1/media?q=&page=` (impl.) | Media picker for the editor: images newest first, 60 per page; `q` matches the file name and the alt text (case-insensitive for ASCII letters only: SQLite `LIKE`); `page` starts at 1 (past the end is the last page). `200` `{"items": [media item], "page": 1, "has_more": false}` |
| PATCH | `/api/v1/media/{id}` (impl.) | Set the alt text: body `{"alt": "…"}` (trimmed, at most 300 characters, empty allowed); `200` with the media item. `404 not_found` for an unknown or non-numeric `{id}` |
| GET | `/api/v1/notifications/unread_count` (planned) | Badge count for the notification bell; the admin pages render the count on the server today |

A media item is `{"id", "url", "thumb_url", "width", "height", "alt", "name", "bytes", "used"}`: `url` is the stored original (`/media/…`), `thumb_url` the 640 px variant once it exists, else the original, `name` the file name it was first uploaded with, `bytes` the size of the stored original, `used` whether a post (any revision, or a trashed post) or a cover uses it.

The write endpoints need the session cookie, the `X-CSRF-Token` header (equal to the CSRF cookie) and a same-origin `Origin` or `Referer`. They answer JSON only: no redirects, even without a session. Every response carries `API-Version: 1`, errors and unknown `/api/v1/...` paths included (those get a JSON 404). Every role may use v1; the services check ownership, so an author gets `404 not_found` for autosaving someone else's post or changing someone else's image (an editor may). The request body limit is 3 MiB. The editor reads an error answer that is not JSON (a reverse proxy's page) from its status: 413 `too_large`, 401 `unauthenticated`, 403 `csrf`, other 4xx stop, 5xx retry.

Errors use `{"error": {"code": "<snake_case>", "message": "<English sentence>"}}`:

| Status | `code` | When |
|--------|--------|------|
| 400 | `bad_request` | Body is not valid JSON or lacks a field |
| 401 | `unauthenticated` | No valid session |
| 403 | `csrf` | CSRF header missing or wrong, or the same-origin check failed (only that check's rejection is rewritten to this code) |
| 404 | `not_found` | Unknown post, image or path, including a non-numeric `{id}` |
| 507 | `disk_full` | The data disk is at the blocked level (95 % used or under 500 MB free): the image upload is refused before the file is read, and the error object also carries `percent`, the used percent of the disk; text saves and autosave are not affected |
| 409 | `in_trash` | The post is in the trash |
| 409 | `conflict` | Any other change that does not fit the post's current state ("reload and try again"); the editor stops autosave with its own message |
| 503 | `upload_busy` | Another upload (an image, an HTML post, a theme or an import) kept the app-wide upload slot for 30 s; the body is read and dropped. Try again in a moment |
| 503 | `image_busy` | The media job kept the image work slot for 30 s (it is making the sizes of a large image). Try again in a moment |
| 413 | `too_large` | Body over 3 MiB, or `content_json` over 2 MiB (the document limit of `render::doc`); an image over 20 MiB (or an upload body over 21 MiB) |
| 422 | `unsupported_type` | The upload is not a PNG, JPEG, GIF or WebP image by its name |
| 422 | `invalid` | The upload is not the image its name says, cannot be cleaned, or is over the dimension caps |
| 422 | `alt_too_long` | Alt text over 300 characters |
| 422 | `invalid_content` | `content_json` is not a document the node allow-list accepts, or is nested too deeply |
| 422 | `invalid_input` | Another field is not valid |
| 500 | `internal` | Unexpected failure (details only in the log), including a service error no v1 endpoint should return |

### 6.4 When to create a new version

Inside a version, only **additive** changes are allowed: new endpoints, new optional request fields, new response fields, new error codes on new paths. Clients must ignore unknown response fields.

A change is **breaking** and needs `v{N+1}` when it removes or renames an endpoint or field, changes a field's type or meaning, makes an optional field required, changes status codes or error codes for existing cases, or changes authentication.

### 6.5 Deprecation

- When `v{N+1}` ships, `v{N}` keeps working for at least **two minor releases** (and at least 6 months after 1.0).
- Responses of a deprecated version carry `Deprecation` (RFC 9745) and `Sunset` (RFC 8594) headers and a `Link` to the upgrade notes.
- The changelog lists the deprecation in the release that introduces it and the removal in the release that removes it.
- At most two versions are served at the same time.

## 7. CLI

```
fpost [serve]                       run the server (default)
fpost migrate                       apply migrations and exit                       (impl.)
fpost healthcheck                   exit 0 if GET /healthz on BIND_ADDR returns 200 (impl.)
fpost create-admin --username U [--name N]
                                    create the first account (an administrator), or   (impl.)
                                    reset the password of an existing account of any
                                    role and end its sessions; password on stdin.
                                    Refuses to add a second account: invite people
                                    from Members (/admin/users)
fpost restore [--list] [--snapshot STAMP] [--check] [--force] [--from drive|s3] [--file PATH]
                                    restore the blog from a backup or a downloaded copy into DATA_DIR     (impl.)
                                    (stop the server first); exit 0 done, 1 refused
                                    or failed, 2 usage
fpost theme check <dir|zip> [--json] [--strict]
                                    the admin upload's checks on a theme folder or   (impl.)
                                    zip; exit 0 pass, 1 refused, 2 usage
fpost --version | --help
```

`fpost theme check` runs before the configuration is read: it needs no
environment, opens no database and writes nothing, so it also works in the
Docker image (`docker run --rm -v "$PWD/my-theme:/theme:ro" IMAGE theme check /theme`).
Its output is the same as `fpost-theme check`'s. Creating, previewing and packing a
theme is the job of the theme kit, a separate binary (`fpost-theme new`, `dev`,
`check`, `pack`): see the [theme authoring guide](theme-authoring.md) and
[themes §11](themes.md#11-tools).

`fpost restore` reads the same environment as `serve` (`DATA_DIR`, `DATABASE_PATH`, `GOOGLE_*`, `BACKUP_*`) and needs no running server; it must not run while one does (see below).

- The destination is S3 when the `BACKUP_S3_*` variables are set, otherwise Google Drive; `--from drive` or `--from s3` chooses when both are set.
- `--list` prints each backup's stamp, local time, size and whether it is encrypted, then exits. It cannot be combined with `--snapshot`, `--check` or `--force`.
- `--file PATH` restores from a downloaded copy (`featherpost-<stamp>.zip`, see `/admin/export`) instead of a destination, with the same checks, `--check`, `--force` and passphrase rules. It cannot be combined with `--from`, `--list` or `--snapshot` (the file holds one backup); a file that is not a copy this blog made is refused. Afterwards the backup chain is forgotten (the next backup is a full one). In Docker: `docker compose run --rm -it featherpost restore --file /data/featherpost-<stamp>.zip`.
- `--snapshot STAMP` restores that backup instead of the newest (stamps are those `--list` prints, for example `20261212T090200Z`).
- `--check` downloads and verifies the backup (every pack's SHA-256, `PRAGMA integrity_check`, the post count) and writes nothing except its own temporary folder under `DATA_DIR/tmp` (`tmp/restore-check/`, removed afterwards; the system's temporary folder, which honours `TMPDIR`, when the data folder does not exist yet); exit 0 or 1. Packs are hashed as they download and never stored, so only the manifest and the database copy are written there. `--list` reads its manifests in the same place. It cannot be combined with `--force`.
- Without `--force` the command refuses when a database file or a non-empty `media/`, `pages/` or `themes/` folder exists (before any download or prompt). With `--force` it moves those to `DATA_DIR/pre-restore-<stamp>/` and deletes nothing.
- Every pack is downloaded, hashed and staged under `tmp/restore/` first; entry names must be relative, without `..`, under `media/`, `pages/` or `themes/`, else the pack is refused. Only then is anything moved into place, the database last, and files get their original modification times back. A failure before that leaves the data folder as it was.
- The passphrase comes from `BACKUP_PASSPHRASE`. When the backup is encrypted and the variable is unset, the command asks for it at a terminal (not echoed) and stops with a message when there is none. A wrong one ends with "wrong passphrase, or the backup was not made with this key" and nothing is written.
- Google Drive without `DATA_DIR/secrets/drive.json` (a new machine): the command prints an authorize URL (redirect `http://localhost`); open it, approve, copy the address of the page that fails to load and paste it back. The result is saved in `secrets/drive.json` (this also happens for `--list` and `--check`; apart from their temporary folder nothing else is written for them). The Google client must list `http://localhost` as a redirect URI.
- At the end it prints the backup used, the number of posts and files, the size and "Start the blog with `fpost serve`.".
- **Locking.** `fpost restore` takes an exclusive lock on `DATA_DIR/restore.lock` without waiting; `serve`, `migrate` and `create-admin` hold it shared while they run. `serve` also holds `DATA_DIR/serve.lock` exclusively, so a second server on the same data folder stops at start ("another `fpost serve` is running"). Each refuses to start while the other holds it, so stop the container first. In Docker: `docker compose run --rm -it featherpost restore`.

## 8. Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `DEPLOY_MODE` | `local` | `split`, `single`, `local` |
| `PUBLIC_HOST`, `ADMIN_HOST`, `PAGES_HOST` | none | required in `split`; `PUBLIC_HOST` required in `single` |
| `PORTFOLIO_HOST` | none | the portfolio's own domain, needed to publish it in `split` mode, optional in `single` (else it is the blog's `/portfolio`): a plain host name with a dot, no scheme, port, path or IP address, different from the other hosts of the mode, else the server does not start. Ignored in `local` |
| `BIND_ADDR` | `0.0.0.0:3000` | listen address |
| `DATA_DIR` | `./data` (`/data` in Docker) | data root |
| `DATABASE_PATH` | `$DATA_DIR/featherpost.db` | SQLite file |
| `WORKER_THREADS` | `2` | tokio worker threads (min 1) |
| `TRUSTED_PROXIES` | none | the reverse proxy's address or range as the app sees it (`10.0.0.2`, `10.0.0.0/24`; several separated by commas). Only these peers and loopback may set the client address with `X-Forwarded-For`, which sign-in rate limiting uses. Unset: any private or loopback peer may. An invalid value stops startup. Not used in `local` mode, where the header is never read |
| `THEME_STORE` | `on` | `on` or `off`; `off` leaves the store routes out of the admin and makes no request to it. Another value stops the server at start |
| `METRICS_ADDR` | none | address of a second listener that serves only `GET /metrics` (Prometheus text format 0.0.4): `featherpost_info{version}`, `featherpost_uptime_seconds`, `featherpost_http_responses_total{class}`, `featherpost_page_cache_bytes`, `featherpost_notification_deliveries_pending`, `featherpost_media_pending`, `featherpost_last_backup_success_timestamp_seconds` (after a first backup), `featherpost_disk_total_bytes` and `featherpost_disk_free_bytes` (after the first storage measurement). No session: bind it to loopback or a private network. Must differ from `BIND_ADDR`; an invalid value stops startup |
| `HEARTBEAT_URL` / `HEARTBEAT_URL_FILE` | none | the ping URL of an outside check ("dead man's switch", for example Healthchecks.io): `https://…` (plain `http://` only to `localhost`, `127.0.0.1` or `[::1]`; no user name, password, query or fragment). The server sends a `POST` (`text/plain`, body `ok`) 30 s after start and then at every interval while the checks of `/healthz` pass, and to `<url>/fail` with the body `database` or `disk` when they do not. Tried once, 10 s limit, no redirect followed, the reply is not read. A secret: never logged, and an invalid value stops startup without quoting it. Off when unset |
| `HEARTBEAT_INTERVAL_MINUTES` | `5` | minutes between beats, 1 to 60; needs `HEARTBEAT_URL` (set alone, or out of range, it stops startup) |
| `MEDIA_DECODE_BUDGET_MIB` | `180` | memory, in MiB, the pixels of one image may take while its smaller sizes are made (whole number, 64 to 4096; anything else stops startup). An image over it keeps only its original. The default fits a 256 MiB container (every 40 MP photo up to 9:16); about 300 suits a 512 MiB one (also 40 MP RGBA). The 40 MP limit does not change ([decision 65](decisions.md)) |
| `LOG_FORMAT` | text (`json` in Docker) | log output format |
| `RUST_LOG` | `info,tower_http=info,sqlx=warn` | log filter; `tower_http=debug` adds one line per request (an access log). Every answer carries `X-Request-Id` (16 hex digits, made by the server, a client's value replaced), and every log line inside a request names it |
| `SESSION_SECRET` / `SESSION_SECRET_FILE` | none | signing key, at least 32 bytes; required in `split` and `single` (`openssl rand -hex 32`). The `_FILE` form reads it from a file and wins when both are set |
| `SMTP_URL` | none | alert email server: `smtps://user:pass@host[:465]` (TLS from the start) or `smtp://user:pass@host[:587]` (STARTTLS, required; never plain text). User and password percent-encoded. A value that does not parse, or that has a password without a user, stops startup; the error names the variable, never the value |
| `SMTP_FROM` | none | sender of alert emails (`a@b` or `Name <a@b>`); checked at startup like `SMTP_URL`. Email alerts can be switched on only when both are set |
| `TELEGRAM_BOT_TOKEN` | none | bot token for Telegram alerts. Secrets (`SMTP_URL`'s password, the token, `GOOGLE_CLIENT_SECRET`, `BACKUP_S3_SECRET_KEY`, `BACKUP_PASSPHRASE`) never appear in logs, pages, the audit log or stored delivery errors |
| `GOOGLE_CLIENT_ID` / `GOOGLE_CLIENT_SECRET` | none | the owner's own Google OAuth client, used for Google sign-in, invites and the Drive backup destination; set both or neither (one alone stops startup, naming the variable) |
| `BACKUP_S3_ENDPOINT` | none | S3-compatible endpoint, `https://…` (`http://` only to `localhost`, `127.0.0.1` or `[::1]`; no user name or password in the URL). The S3 destination needs the endpoint, `BACKUP_S3_BUCKET`, `BACKUP_S3_ACCESS_KEY` and `BACKUP_S3_SECRET_KEY`; with some but not all set, startup stops and the error names the missing ones |
| `BACKUP_S3_BUCKET`, `BACKUP_S3_ACCESS_KEY`, `BACKUP_S3_SECRET_KEY` | none | bucket and credentials of the S3 destination |
| `BACKUP_S3_REGION` | `us-east-1` | signing region (R2 accepts `auto`; B2 and Oracle need their own) |
| `BACKUP_S3_PREFIX` | `featherpost/` | key prefix in the bucket; a trailing `/` is added when missing |
| `BACKUP_PASSPHRASE` | none | encrypts backups (age, scrypt); at least 12 characters or startup fails. Used as given, never shown or logged |

The secrets (`SESSION_SECRET`, `SMTP_URL`, `TELEGRAM_BOT_TOKEN`, `GOOGLE_CLIENT_SECRET`, `BACKUP_S3_SECRET_KEY`, `BACKUP_PASSPHRASE`, `HEARTBEAT_URL`) can each come from a file instead: `<NAME>_FILE` holds its path (Docker secrets). The file wins when both are set; only the line ending at its end is removed (a passphrase keeps its spaces), and a file that cannot be read stops startup with an error naming the variable.

Alert recipients are set in admin Settings › Alerts. Planned: upload limits, `THEME_STORE_ENABLED`, `THEME_STORE_URL`.
