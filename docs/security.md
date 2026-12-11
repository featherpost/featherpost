# Security

This document is for people who write or review Featherpost code. It lists what we protect, where the trust boundaries are and which control covers each risk. Items marked **(impl.)** are in the code today; everything else is the agreed design for later milestones.

Related documents:
- [SECURITY.md](../SECURITY.md): how to report a vulnerability.
- [System design §5](system-design.md#5-security-model): short summary of the security model.
- [Conventions §1](conventions.md#1-rust): coding rules, including the security rules every PR follows.

## 1. What we protect

| Asset | Why it matters |
|-------|----------------|
| Admin sessions and accounts | Whoever holds them controls the whole site |
| Content (posts, revisions, media, HTML posts) | Must never be lost or silently changed ([decision 11](decisions.md)) |
| Secrets (session secret, OIDC client secret, SMTP URL, Telegram bot token, backup keys) | Give access to other systems |
| Readers of the public blog | Must not be served malware, trackers or injected scripts |
| The server | Small VPS shared with other software; must not be taken over or exhausted |

## 2. Threats

| Actor | Can do | Main risks |
|-------|--------|------------|
| Anonymous visitor | Any HTTP request to any host | Password guessing, injection, resource exhaustion, probing admin routes |
| Author of an uploaded HTML post or theme | Runs JavaScript and templates on our origins | Stealing admin sessions, acting as the admin, phishing readers |
| Signed-in user with a lower role (v0.4) | Uses admin routes | Privilege escalation, reading or changing other users' content |
| Malicious upload (zip, Markdown, image) | Sent by an admin who trusts the file | Path traversal, zip bombs, files that execute or render as HTML |
| Compromised dependency or theme store entry | Code in our build or install path | Supply-chain compromise |

Out of scope: an attacker who already has shell access to the host or the Docker daemon, and denial of service beyond what rate limits and body limits can absorb (that is the reverse proxy's or the hosting provider's job).

## 3. Trust boundaries

The central rule: **untrusted code never runs on the admin origin**.

| Boundary | `split` mode | `single` mode | `local` mode |
|----------|--------------|---------------|--------------|
| Admin | `ADMIN_HOST` only; `/admin` is not routed on other hosts (impl.) | `PUBLIC_HOST/admin` | any host |
| HTML posts (impl.) | `PAGES_HOST`, served by the app (only published current versions, or a signed preview path); every response sandboxed with `Content-Security-Policy: sandbox` (opaque origin, also when a page is opened on its own); embedded with `<iframe sandbox>` without `allow-same-origin`; `frame-ancestors` limited to the public host | `/p/…` with `Content-Security-Policy: sandbox` (opaque origin), served by the app | as `single` (the sandbox still applies; no TLS) |
| Theme JavaScript | runs only on `PUBLIC_HOST` | disabled | allowed |
| Previews of themes and drafts | on the public host with a signed, short-lived token; never on the admin origin | same | same |
| Unknown `Host` | `421 Misdirected Request` (impl.) | same | accepted |

`local` mode has no host isolation (only HTML posts keep their CSP sandbox) and no TLS. It is for development and LAN testing only; the server logs a warning at startup when it binds to a non-loopback address in `local` mode.

## 4. Controls

### 4.1 Authentication

- Passwords are hashed with **argon2id** (`argon2` crate defaults or stronger); hashes are never logged or sent to the browser (impl.). An unknown username is checked against a dummy hash so both cases take the same time (impl.).
- Minimum password length 12 characters, maximum 1024 bytes; no composition rules; reject the 10,000 most common passwords (impl.).
- Login is **rate limited** per client IP and per username (impl.): failures 1–4 are free, then each failure locks for 1, 2, 4, 8 and at most 15 minutes (`429`). The limiter is in memory, so a restart clears it. Behind the proxy the client IP is the last `X-Forwarded-For` entry, trusted only when the TCP peer is a loopback or private address. The shipped Caddy configuration overwrites that header; a self-managed proxy must too (see `deploy/docker-compose.no-proxy.yml`), and in `local` mode every LAN peer is trusted. IPv6 clients are counted per /64; usernames are keyed by their SHA-256; the limiter keeps at most 10,000 keys. At most two argon2 computations run at once, and each attempt is counted before the password is checked, so parallel requests cannot exceed the limit. The error message is the same for an unknown username and a wrong password (impl.).
- **First-run setup** uses a one-time token printed in the logs at start while no account exists; `/admin/setup` returns `404` without the right token and once an admin exists (impl.). `fpost create-admin` creates the account or resets its password from the command line, reading the password from stdin without echo on a terminal (impl.); while v0.1 has one administrator it refuses to create a second account and names the existing username.
- **Google sign-in** (OIDC + PKCE, `state` and `nonce` checked) only links to users that already exist; it never creates accounts ([decision 10](decisions.md)). The ID token's `email_verified` must be true.
- Disabled users (`users.disabled_at`) cannot sign in and their sessions stop working (impl.); deleting the rows comes with user management (v0.4).

### 4.2 Sessions and cookies

- Session cookie `__Host-session`: `Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/`, no `Domain`, so it is bound to the admin host (impl.). In `local` mode (plain HTTP) the cookies are `fp_session` and `fp_csrf` without `Secure` and without the `__Host-` prefix, which browsers only accept over HTTPS.
- Session IDs are 256-bit random values; the `sessions` table stores only their SHA-256 hash (impl.).
- A new session ID is issued at sign-in and the old one is deleted (impl.); the same applies to privilege changes once roles exist.
- Idle timeout 7 days, absolute lifetime 30 days. Sign-out deletes the row, not only the cookie (impl.). Expired rows are deleted at each sign-in for now.
- Changing the password signs out every other session of that user; Settings also has "Sign out all other devices" (impl.). Wrong current passwords are audited and rate limited per account like sign-in (impl.).
- Preview tokens are signed (HMAC with `SESSION_SECRET`), carry the target and an expiry of at most 30 minutes, and give read-only access to one preview.
- Post preview links (impl.): the token is `{post_id}.{expires_at}.{mac}`, with the MAC (HMAC-SHA256, base64url without padding) over `{post_id}.{expires_at}`. The key is HMAC-SHA256(`SESSION_SECRET`, `"featherpost preview v1"`), so the session secret itself never signs anything else. With no secret (`local` mode) the key is 32 random bytes per process, so previews stop working at restart. Verification parses canonical ids only and compares in constant time; an expired, tampered, unknown or trashed target gets the same plain 404. `/preview/{token}` exists only on the public routes (the public host in `split` mode). The token is part of the URL, so it appears in request-trace logs; that is acceptable because it expires within 30 minutes and only shows a post the admin could read anyway.

- Page previews of HTML posts (impl.): `{base}/t/{token}/{path}` on the pages origin takes a token `{post_id}.{version}.{expires_at}.{mac}`, the MAC being HMAC-SHA256 over `{post_id}.{version}.{expires_at}` under HMAC-SHA256(preview key, `"featherpost page preview v1"`), so post, theme and page tokens never verify as each other. Same rules as post previews: canonical numbers, exactly four fields, at most 30 minutes ahead, constant-time comparison, a trashed post or any bad token is the same plain 404, `Cache-Control: no-store`. The admin never sees this token directly: the post preview page (`/preview/{token}`) builds it for the post's current version.

- Theme previews (impl.): `/preview/theme/{token}` (public routes only) takes a token `t.{key}.{expires_at}.{mac}`, where `key` is `default` or `name@version` and the MAC is HMAC-SHA256 over `t.{key}.{expires_at}` under HMAC-SHA256(preview key, `"featherpost theme preview v1"`), so post and theme tokens never verify as each other. A valid token for an installed theme that loads is stored in the cookie `fp_theme_preview` (host-only, `Path=/`, `HttpOnly`, `SameSite=Lax`, `Secure` outside `local` mode, `Max-Age` = the token's remaining life, at most 30 minutes) and the browser goes to `/`; anything else is a plain 404. With that cookie every public page renders in the preview theme with its saved options and a banner, skips the page cache on read and write, and is sent with `Cache-Control: no-store`, `X-Robots-Tag: noindex` and no `ETag`; other visitors are unaffected. A token issued before the last theme activation (kept in memory, so a restart forgets it) counts as invalid: activating a theme ends older previews. An invalid, expired or tampered cookie, or one naming a deleted theme, is ignored and cleared. `/preview/theme/exit` clears it.

### 4.3 CSRF and request origin

- `GET` and `HEAD` never change state.
- Every state-changing request carries a CSRF token (form field `_csrf` or header `X-CSRF-Token` for htmx), compared in constant time with the CSRF cookie (double submit; impl. for forms). The CSRF cookie lives as long as a session (30 days), so a browser restart does not break the next form.
- In addition, the `Origin` header (or `Referer` when `Origin` is missing) must match the request host; requests without either are rejected with `403` (impl.).
- No CORS headers are sent by the admin or the JSON API; cross-origin reads are blocked by the browser.
- The versioned JSON API ([api.md §6](api.md#6-json-api-versioned)) follows the same rules while it uses session cookies; bearer-token clients (planned) are exempt from CSRF because the browser never sends the token on its own.

### 4.4 Authorization

- Permission checks live in **services**, not only in handlers ([conventions §2.2](conventions.md#22-layers-in-src)). A handler that forgets a check must still be safe.
- v0.1 has a single administrator; from v0.4 every service function takes the acting user and checks the role (`admin`, `editor`, `author`).
- Objects are looked up by ID **and** checked for ownership or role; a guessed ID returns `404`, not `403`, so their existence does not leak.

### 4.5 Output and content

- Templates auto-escape (minijinja); manual HTML uses `web::escape` (impl.). `|safe` is allowed only on HTML produced by `render::` and must have a comment saying where it came from.
- Rich text is stored as JSON and rendered from an **allow-list** of nodes, marks and attributes; links allow only `https`, `http` and `mailto`; the result is sanitised again with ammonia (impl.: `render::doc`, `render::sanitize`). The allow-list is the table in the module documentation of `src/render/doc.rs`: unknown nodes keep only their text, unknown marks and failing attributes are dropped, colours must be `#rrggbb`, fonts come from a fixed list and become classes, links may also be same-site paths (`/…`, `#…`), images need `http(s)` or exactly a stored image URL `/media/<aa>/<sha256>.<ext>` (impl.; the ammonia pass applies the same `src` rule to `<img>`, so no other relative or protocol-relative image source survives). Input over 2 MiB or nested more than 100 levels is refused before parsing.
- Markdown imports (impl.) go through the same pipeline: `render::markdown` (pulldown-cmark with tables, strikethrough, task lists, footnotes, GFM alerts and wikilinks; nothing else) builds editor JSON from the fixed mapping in its module documentation, and the draft is created through `render::doc` and ammonia like any editor save. Raw HTML in Markdown is dropped, not passed through, with two exceptions ([decision 53](decisions.md)): `<br>` becomes a line break, and `<img>` is read by a strict single-tag scanner (`src` and `alt` only) and resolved exactly like a Markdown image, so it ends up as a stored image, a remote `http(s)` image or a "missing image" box. The text inside other inline tags is kept; block HTML, comments and `<script>`/`<style>` bodies are removed and counted in the report. Links to other files of the upload, wikilinks and other schemes lose the link and keep their text (listed in the report). Input is bounded: 512 KiB per Markdown file, 16 KiB of front matter, 20 levels of block nesting, and the produced JSON stays under the editor's 2 MiB limit (`error.import_too_long` otherwise); the conversion is linear in the input. Front matter YAML is read by our own subset parser that never expands anchors, aliases or tags.
- Embeds are limited to YouTube (`youtube-nocookie.com`) and Vimeo and are rendered by our own template, never from user-supplied iframe code (impl.: the `embed` node takes a provider and a video ID only).
- User-facing errors never contain internal messages, SQL, paths or stack traces.

### 4.6 Response headers

| Header | Where | Status |
|--------|-------|--------|
| `X-Content-Type-Options: nosniff` | all responses | impl. |
| `Referrer-Policy: strict-origin-when-cross-origin` | all responses | impl. |
| `Content-Security-Policy: default-src 'self'; frame-ancestors 'none'; base-uri 'self'` | admin, in every mode | impl. |
| `Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; frame-ancestors 'none'; base-uri 'self'; form-action 'self'` | editor pages and the revision preview only (`/admin/posts/new`, `/admin/posts/{id}/edit`, `/admin/posts/{id}/revisions`); in `split` mode `form-action` also lists `https://PUBLIC_HOST` so the preview redirect is allowed | impl. |
| `X-Robots-Tag: noindex, nofollow` | admin, in every mode | impl. |
| `Content-Security-Policy: default-src 'none'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; base-uri 'none'; form-action 'none'`, `Cache-Control: no-store`, `X-Robots-Tag: noindex, nofollow`, `Referrer-Policy: no-referrer` | `/preview/{token}` | impl. |
| The public headers with `Cache-Control: no-store`, `X-Robots-Tag: noindex` and no `ETag` | public pages seen with a valid theme preview cookie | impl. |
| `Cache-Control: no-store`, `Referrer-Policy: no-referrer` | `/preview/theme/{token}` | impl. |
| `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'` | every theme asset (`/assets/...`, built-in theme included) | impl. |
| `Strict-Transport-Security: max-age=31536000; includeSubDomains` | all hosts, set by Caddy | impl. (deploy) |
| `Content-Security-Policy: default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; font-src 'self'; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'`, `Cache-Control: no-cache` and an `ETag` (`304` on a match) | every public HTML page; `/search` and 404s send `Cache-Control: no-store` instead | impl. |
| The public policy with the pages origin (`https://PAGES_HOST` in `split`, `'self'` otherwise) added to `frame-src` and `script-src 'sha256-…'` (the hash of the height listener, [§4.9](#49-html-posts)) instead of `'none'` | public pages that embed an HTML post (display mode `embedded`), the page cache keeps this policy with the page | impl. |
| The public policy with the pages origin added to `frame-src`; `script-src` stays `'none'` | the bare full-screen page of an HTML post | impl. |
| The preview policy extended the same way (frame source; listener hash when embedded) | `/preview/{token}` of an HTML post | impl. |
| `Content-Security-Policy: sandbox allow-scripts allow-popups allow-forms; frame-ancestors https://PUBLIC_HOST`, `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff` | every response of the pages host in `split` mode, `404`s, `405`s and `resize.js` included (not `/healthz`, which is plain JSON) | impl. |
| `Content-Security-Policy: sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'self'`, `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff` | every response under `/p/` in `single` and `local` mode, `404`s included | impl. |
| `Cache-Control: public, max-age=31536000, immutable` (current version of a published post) or `no-store` (previews, every 404); `Accept-Ranges: none` | page files | impl. |
| `Cache-Control: no-store` | admin pages and anything with a session | impl. |
| `Content-Type` from the stored type, `Content-Length`, `Cache-Control: public, max-age=31536000, immutable`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox`, `Accept-Ranges: none`; a `404` gets `Cache-Control: no-store` with the same `nosniff` and policy | `/media/<aa>/<sha256>.<ext>` on the public, admin and one-host routers (never the pages host), outside the page cache, theme preview, session and CSRF layers | impl. |

Public pages run no script at all (`script-src 'none'`), except one: a page that embeds an HTML post allows the fixed height listener by its hash and nothing else. Admin pages load scripts from their own origin (`default-src 'self'`). In `split` mode that is only `/admin/assets/`, because the admin host serves nothing else. In `single` and `local` mode `'self'` also covers the files of HTML posts under `/p/…`: an HTML post's `.js` file is same-origin with the admin, so markup injected into an admin page could load it there. Today only the administrator can upload HTML posts, so this gives nobody more than they have; a path-restricted admin `script-src` (`/admin/assets/` only) is planned with roles (v0.4), before lower roles can upload.

The editor CSP is the only admin policy that differs from the strict one, and it allows two things the strict one does not. `img-src` accepts any `https:`, `http:` and `data:` image, because posts embed images from anywhere and the editor shows them. `style-src` allows `'unsafe-inline'` because the editor sets inline styles from script (text colour and font marks from TipTap, and the position of toolbar panels). Scripts stay `'self'` only: `'unsafe-inline'` applies to styles, never to `script-src` (which falls back to `default-src 'self'`), so injected markup cannot run code. Content typed in the editor is validated and sanitised on the server before it is stored ([§4.5](#45-output-and-content)).

### 4.7 Uploads and imports

- Limits from Settings ([decision 19](decisions.md)), enforced while streaming, not after buffering: image 20 MB, zip 100 MB, 2,000 files per zip. The reverse proxy's `request_body max_size` must exceed the biggest limit plus multipart overhead (the shipped Caddyfiles use 110 MB); operators who raise a limit in Settings must raise it too.
- File type is checked by extension **and** magic bytes. Only the allow-listed types of phase 1 are accepted.
- **SVG** is not accepted as a media upload (it can carry scripts and is served from the public origin). SVG inside an HTML post bundle is fine because it lives on the pages origin. An SVG referenced by an imported Markdown post is reported as an unsupported type and becomes a "missing image" box.
- Zip extraction rejects absolute paths, `..` components, symlinks, device files and entries whose name is not valid UTF-8; names are NFC-normalised; the total uncompressed size and the per-entry compression ratio are capped (zip-bomb check).
- **Media store (impl.; [decisions 48](decisions.md) and 64 to 69).** Images come from the images library (`/admin/media`, one or more files), the editor (`POST /api/v1/media`, one file) and imported Markdown posts. Each is PNG, JPEG, GIF or WebP, decided by magic bytes; the extension must agree (a `.png` holding JPEG bytes is refused as invalid), at most 20 MiB, 16 384 px a side and 100 megapixels (read from the header), at most 500 distinct images per import. The stored extension comes from the sniffed type. Uploads take the app-wide heavy-upload slot. Files are content-addressed by the SHA-256 of the **uploaded** bytes: `DATA_DIR/media/<aa>/<sha256>.<ext>`, written to `media/.tmp-<random>/`, cleaned there, then hard-linked into place; an existing file is never rewritten, and the same bytes are one file and one `media` row. The original name and the alt text are kept only in the database and are escaped on output.
- **Metadata removed on store ([decision 64](decisions.md)).** Before a new file is linked into place, `services::image_clean` rewrites it at byte level, without decoding: JPEG APP1 (Exif, XMP), APP13 (IPTC/Photoshop), APP2 other than the ICC profile, and comments; PNG `eXIf`, `tEXt`, `zTXt`, `iTXt`, `tIME`; WebP `EXIF` and `XMP ` (their VP8X flags cleared, the RIFF size rewritten); GIF comment extensions; and every byte after the image's end marker (motion-photo videos, second pictures, vendor blocks can hide a location there). An orientation other than 1 survives as a minimal Exif block holding only tag 0x0112. A file whose structure cannot be parsed is refused (`invalid`). Files stored by v0.2 (`clean = 0`) are cleaned in place by the media job (temporary file renamed over the original); one that cannot be parsed after 3 attempts is left as it is, still served, and marked in the library (`variant_error` `clean`), so its owner can delete or replace it. The import report lists JPEGs that carried a GPS location and says it will be removed. HTML post files are a separate store and are served as uploaded.
- **Decode budget ([decision 65](decisions.md)).** Only the media job decodes images, one at a time in the whole app, so no request decodes anything. The header is read first: more than 40 megapixels (displayed size) or an animated GIF/WebP gets no variants and nothing is decoded. The 40 MP cap is fixed (decode-bomb protection). The decoder's colour type is read first: an image whose pixels would take more than the work budget while its variants are made (decoded picture, its 8-bit copy, the resizer's intermediate and the largest variant) is refused before decoding (`too_many_pixels`). The budget is 180 MiB by default, set with `MEDIA_DECODE_BUDGET_MIB` (64 to 4096, anything else stops startup): a 40 MP RGB photo fits, landscape or portrait up to 9:16, a 40 MP RGBA one does not. Decoding runs under `image::Limits` with an allocation cap of the budget plus 16 MiB (196 MiB by default). No image is stored while one is decoded (the image work slot, below). A decode or encode error, or a crash, costs one of 3 attempts; then the row is closed and the original stays the only file served. The peak memory is measured in [benchmarks](benchmarks.md) for 40 MP JPEGs (landscape, portrait, turned by Exif), a 40 MP 9:16 JPEG, a 40 MP WebP, the largest RGBA PNG admitted and a 19 MiB upload sent during a 40 MP decode: at most 220 MiB resident with the image work slot (build G), under the container's 256 MiB, at the default budget.
- **Variants.** WebP files `<aa>/<sha256>-<w>.webp` (`w` 640, 1280 or 1920) are written to a temporary file and renamed into place. They are served like originals but are never media URLs in post content: only originals (`<aa>/<sha256>.<ext>`) are accepted as image `src` or counted as references. `width`, `height` and `srcset` on a public page come only from the media table, never from a post's HTML.
- **Serving** ([decision 49](decisions.md)): the app answers `/media/…` only for names of the exact form (an original, or one of its three variants), reading only that file (§4.6 for the headers). A media URL is public whatever the status of the posts using it (a draft's image too); the name is the SHA-256 of the bytes, so it cannot be guessed without the file. `sandbox` and `nosniff` keep a file from running as a page even if opened directly.
- **References and purge.** Every save, autosave, create and revision restore of a text post adds `post_media` rows for the `/media/…` URLs in its JSON (image `src` and link `href`); rows are never removed while the post exists, because an older revision can be restored. Purging a post deletes, in its transaction, the media rows no other post references; after the commit each file is removed only if no `media` row names its path any more (an import may have stored the same bytes again meanwhile). That check and the unlink run while holding the single write connection, so an import cannot commit a row for the path in between; a confirm that finds its file gone copies it again inside its own transaction. Trash keeps everything. A post's cover is a reference too (`posts.cover_media_id`, `ON DELETE RESTRICT`); a purge clears it before releasing the image. **Deleting from the library** ([decision 68](decisions.md)) is allowed only when no revision of any post (trashed posts included) and no cover uses the image; it removes the row first, then the original and its variants, under the same write-lock rule. There is no media trash. Known limit: a crash between storing an image file and the commit of its row leaves a file with no `media` row, which nothing removes until the cleanup tool (M13).
- **Import sessions (impl.; [decision 51](decisions.md)).** Each upload streams to `DATA_DIR/tmp/import-<id>/` (`id` = 32 lowercase hex from the random token helper, checked before the disk is touched) while it is counted and hashed, so it is never held in memory; the folder holds `meta.json`, the upload, the unpacked files and `report.json`. A session belongs to the user who uploaded it: another user, an unknown, malformed or expired id all get the same `404`. Sessions live 24 hours; a user has at most 3 (a fourth upload deletes the oldest); cancel deletes at once; maintenance removes expired ones hourly. Expired sessions are removed without taking the upload slot (when a request loads one, and by maintenance), so a confirm that crosses the 24-hour mark can lose its folder midway; it then fails cleanly, removing the files it created. A confirmed session keeps only `meta.json` with the post id, so a repeated confirm goes to the same post.
- **Paths in an import.** Archive paths go through the safe zip reader (below). Image references are stripped of `<…>`, `?query` and `#fragment`, percent-decoded once, NFC-normalised and resolved against the entry's folder (or the bundle root for `/…`); one that climbs out of the bundle, or uses `data:`, `file:`, `//host` or another scheme, is refused as an unsupported source. Only files from the stored archive index are read. Added images are placed only at the resolved path of a missing reference and never overwrite a file.
- **One heavy upload at a time.** A theme upload, an HTML post or version, an import upload, adding images and confirm share one app-wide slot (`services::staging`), taken before the body is read. The slot moves into the blocking work (and into confirm's own task), so it is released only when that work ends, also when the client disconnects; a confirm always runs to the end. Cancel waits for the slot rather than deleting a folder a running step is writing. Storing an image (library, editor, each image of an import confirm) and the import analysis of each image (read and cleaned in memory, on upload, add, entry change and at the start of confirm) also take the image work slot, which the media job holds while it reads, cleans or decodes an image: the request waits, in turn, instead of adding its memory to a decode's. After 30 s it gives up with "try again in a moment" (API `503 image_busy`, logged at warn).
- Uploads are written to a temporary folder first and moved atomically into place; a `.tmp-*` folder left by a crash is removed by maintenance after an hour.
- Nothing uploaded is ever executed on the server.
- The site logo and page icon (Blog › Logo and icon) are PNG, JPG or WebP (the icon also ICO), at most 2 MB, checked by magic bytes and by the size in the image header (logo 16 to 4096 px a side; icon square, 180 to 4096 px). SVG is refused. The upload is a multipart form whose `_csrf` field comes before the file, so no file byte is read without a valid token; the file is kept only up to 2 MB; past that the rest of the body is read and dropped (route body limit 16 MB) so the browser gets the size message instead of a reset connection, and the admin page checks the size before sending. The bytes live in the database and are served at `/site-image/{kind}-{hash16}.{ext}` with their stored `Content-Type`, `X-Content-Type-Options: nosniff` and an immutable cache header; any other name is a plain `no-store` 404. The original file name is kept only for the settings page, escaped on output. Setting and removing either image is written to the audit log.

### 4.8 Themes

- The blog's fonts are served by the app itself, same-origin, at `/fonts/fonts.css` and `/fonts/{file}` on both hosts, so the Content-Security-Policy is unchanged (`font-src 'self'`, `style-src 'self'`): no third-party font host is contacted. Only the embedded catalog's exact file names answer (anything else is a 404), responses carry `nosniff`, and the owner's choice is limited to the catalog (a name outside it is refused); the font licences (OFL) are served next to the files. Saving the choice is written to the audit log as `settings.fonts`.
- Templates run in minijinja with no filesystem or network access beyond the theme's own files, and with a **fuel limit** (impl.: 2 000 000 instructions per render) so a template cannot loop forever. Undefined variables are errors (Strict mode), `t()` fails on a missing or unused argument, and auto-escaping is on for `.html`; the only `|safe` is `post.body_html`.
- Public pages contain no script: the built-in theme ships no JavaScript and the public policy is `script-src 'none'`, so the browser runs no script on a public page, not even a same-origin file. Fonts are self-hosted (`font-src 'self'`), so a reader's browser contacts no third party to render a page; each family ships with its OFL-1.1 notice.
- The public page cache cannot be filled from outside (impl.): its key uses the configured public host, and in `local` mode (which answers any `Host`) a page is stored only when the raw `Host` is exactly `localhost`, `127.0.0.1`, `[::1]` or a configured host, with no port or with the server's own listening port (from `BIND_ADDR`); every other spelling (`localhost.`, `localhost:00080`, another port) is served but not stored, so distinct `Host` headers cannot grow it to its 32 MiB cap. A write that fails with a 4xx never clears it; one that answers 5xx does, because it may have committed. Failure to read a rendered body gives the public 500 with `no-store` and the public CSP.
- Previews render through the theme, so their policy adds `'self'` for styles and fonts but still allows no script.
- Theme uploads (impl.) go through the shared safe-zip reader (also meant for imports): at most 20 MiB, 500 entries, 50 MiB unpacked and a compression ratio of 100 per entry; no absolute or `..` path, no `\`, NUL, symlink or device; names NFC-normalised, one shared top folder stripped. Only the files listed in [themes §10](themes.md#10-uploading-installing-and-switching) are accepted, anything else is refused by path. The zip is unpacked to a temporary folder under `DATA_DIR`, checked (manifest, catalogs, templates, options, a render of every template with sample data in both languages) and only then moved into `DATA_DIR/themes/<name>/<version>/`; on any failure the temporary folder is removed.
- Themes contain no JavaScript: a `.js` file, a `<script` or an `on…=` attribute in a template is refused at upload. This is a source check; the real defence is the public `script-src 'none'` policy, which blocks all script, inline or from a file, even one a template assembles at render time.
- Installed versions are immutable and cannot be overwritten; the built-in `default` name is reserved. Installs, activations and deletes are audited.
- Activating a theme whose real pages fail renders that request with the built-in theme instead (logged once), so a bad theme cannot take the site down.
- Theme assets (impl.) are served with `nosniff`, an explicit content type and a policy that allows no script (`default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'`), so an SVG with a `<script>` cannot run when opened directly; `.html` files in a theme are never served as pages. The hashed URL is also checked: a wrong hash is a 404.
- Theme JavaScript does not exist in v0.2, so there is nothing to strip in `single` mode; if it is ever allowed, it must stay off in `single` mode because it would share an origin with the admin.
- Theme store installs check the signature of `index.json` and the SHA-256 of each release zip before running the normal upload pipeline ([decision 14](decisions.md)).
- One validator (impl.): the upload, `fpost theme check` and `fpost-theme check` all call `fp_theme::check::check_zip` from the `fp-theme` library; a folder is packed in memory and checked as that zip. A check outside the admin therefore never passes a theme the upload refuses. `fpost theme check` runs before the configuration is read: it opens no database, reads no secret and writes nothing.
- The theme kit's preview, `fpost-theme dev` (impl.), is an author's tool, not a second blog. It binds `127.0.0.1:4000` by default and prints a warning for any non-loopback address. Against DNS rebinding it answers only requests whose `Host` is `localhost`, `127.0.0.1`, `[::1]` (any port) or the bound address; anything else, a repeated or non-text `Host` included, gets `421`. It renders sample data only (no `DATA_DIR`, no database, no environment) and writes nothing. Theme pages get the same `PUBLIC_CSP` as the blog (from `fp_theme::csp`; the sample HTML post adds `'self'` as a frame source for its placeholder), assets the same asset policy, and the placeholder frame page the sandbox policy. Assets are served from memory by exact path and hash, never read from disk per request. The kit and error pages escape every theme- or request-derived string and have their own policy (`default-src 'none'; style-src 'unsafe-inline'`, the kit page also `form-action 'self'; frame-ancestors 'none'`). `/_kit/set` is a `GET` form: a cross-site request can change only the in-memory preview settings (language, logo, option values), which is accepted.

### 4.9 HTML posts

An HTML post is a page (or a zip of a page with its CSS, JavaScript, images, fonts…) that the admin uploads and readers' browsers run as is. Its script is trusted by nobody: it must not reach the blog's or the admin's origin in any mode (impl.).

- **Own origin.** In `split` mode the files are served from `PAGES_HOST`, which serves only the pages routes ([api §4.1](api.md#41-pages-routes-html-post-files); `/healthz` answers on every host). In `single` and `local` mode they are served under `/p/`. In every mode each pages response carries `Content-Security-Policy: sandbox allow-scripts allow-popups allow-forms`, which gives the page an opaque origin: it cannot read the blog's cookies or storage, and its requests are cross-site. In `split` mode this also holds when a page is opened on its own (the theme's "full screen" link opens the page URL at the top level): HTML posts share the pages host, but none can use its storage or cookies, set cookies for a parent domain, or register a service worker there. Every pages response carries its isolation policy, `404`s, `405`s, previews and `resize.js` included. `PAGES_HOST` is usually same-site with the admin host (a sibling subdomain), so same-site cookies would be sent on requests it makes there; the session cookie is host-only and every admin write still needs the CSRF token and a same-origin `Origin` ([§4.3](#43-csrf-and-request-origin)).
- **Frame.** The public page frames it with `<iframe sandbox="allow-scripts allow-popups allow-forms" loading="lazy" referrerpolicy="no-referrer" title="…">`, never `allow-same-origin`, so even in `split` mode the framed page runs in an opaque origin. `frame-ancestors` lets only the public host (`split`) or the same origin frame it.
- **Height.** The server inserts `<script src="{base}/_featherpost/resize.js"></script>` before the last `</body>` of every served `.html`/`.htm` file. That script posts `{ featherpost: "height", value }` (the height of the `<html>` box, or the body's overflow when larger) to `parent` with target `"*"` (the frame has no origin the parent could name); it carries nothing else. The parent's listener is one fixed inline script (`web::frame::LISTENER_JS`) allowed by its SHA-256 in `script-src`; it accepts a message only when `event.source` is its own frame's window and the value is a finite number, and clamps the height to 300–20 000 px. A page can therefore only change the height of its own frame, within those bounds. Limits of the measurement: content positioned against the viewport (`position: fixed`, or absolute against it) is not measured; a page styled `html, body { height: 100% }` is always at least as tall as its frame, so the frame never shrinks below its current height (the theme's default, `80vh` in the built-in theme, at first); content sized in viewport units taller than `100vh` grows with each new frame height, so the frame grows up to the 20 000 px clamp and the page scrolls inside it.
- **What is served.** Only the current version of a published post that is not in the trash, at `{base}/{post_id}/v{n}/…`; drafts, scheduled and trashed posts and older versions are a plain `404` with `no-store`. Previews use a signed page token ([§4.2](#42-sessions-and-cookies)); a trashed post's preview is a 404 too. Every file of a preview, assets and in-bundle links included, sits behind the same token, so a preview left open past its 30 minutes stops loading files it has not loaded yet; open the preview again from the admin. The served version is cached as `immutable` for a year: after a rollback, an unpublish or a trash the app stops serving the old URL at once, but a copy a browser or proxy already cached is not recalled.
- **Paths.** The path is percent-decoded once; empty, `.` and `..` segments, `\` and NUL are refused; only plain components are joined to the version folder, and the canonical file must still lie inside the canonical version folder and be a regular file (a link pointing out is a 404).
- **Uploads.** `.html`/`.htm` (at most 10 MiB, stored as `index.html`) or `.zip` (at most 100 MiB, 2 000 entries, 200 MiB unpacked, compression ratio 100 per entry, every `.html`/`.htm` file in it at most 10 MiB) through the shared safe-zip reader (no absolute or `..` path, `\`, NUL, symlink or device; no file whose path is also another file's folder, such as `a` next to `a/b`; one top folder stripped; `__MACOSX/` and `.DS_Store` dropped). Only these extensions are stored: `html htm css js mjs json map txt xml csv svg png jpg jpeg gif webp avif ico bmp woff woff2 ttf otf eot wasm mp3 wav ogg`; other files are skipped and listed to the admin. The entry is `index.html` (or `index.htm`) at the root, else the only root page; otherwise the upload is refused. The zip is unpacked one file at a time, each written straight to `pages/.tmp-<random>/` (only the entry page is read back, for its title and text), so an upload needs about its own size in memory; the folder is then renamed to `pages/<post_id>/v<n>/` inside the write transaction; any failure removes it. One heavy upload (a theme, an HTML post or version) runs at a time, app-wide: a second one waits, before its body is read, until the first is done. The slot moves into the blocking work that unpacks, so a client that disconnects mid-upload does not free it before that work ends. A `.tmp-*` folder left by an interrupted upload directly in `pages/`, `themes/`, `media/` or `tmp/` is removed by the hourly maintenance once it is more than an hour old (links are never followed). The 10 MiB cap on HTML files also bounds the memory of serving one, since an HTML file is read whole to insert the resize script; at most four are read that way at once.
- **Immutable versions.** A version is never changed or deleted while the post exists: a new upload adds `v<n+1>`, a rollback only changes which version is current. Trash keeps the files; purge removes `pages/<post_id>/` after the database commit.
- **Content type** comes from the extension with `nosniff`; SVG and HTML in a bundle are fine because they live on the pages origin. `.html`/`.htm`, `.css`, `.txt` and `.csv` are sent with `charset=utf-8`, which overrides a page's own `<meta charset>`: pages and text files must be UTF-8 (a page saved in another encoding shows garbled text).
- **Audit.** `post.created` (`{kind: "html", version, sha256}`), `post.html_version_added` (`{version, sha256}`), `post.html_rolled_back` (`{version, previous}`), `post.display_mode_changed` (`{mode}`) and `post.meta_saved` (`{slug}`, details saved on the HTML post page), plus the usual publish, trash and purge entries; target `post:<id>`.
- **Text paths stay away.** The rich-text editor, revisions, autosave and revision restore refuse HTML posts (the editor URL redirects to the HTML post page; the others answer 404), so no revision is ever attached to one.

### 4.10 Outbound requests

The server makes outbound requests only for: Google OIDC, SMTP, Telegram, backups, the theme store and (later) webhooks.

- Every outbound request has a connect and total timeout and a response size limit.
- URLs that admins type (webhooks, custom backup endpoints) are resolved first and **rejected if they point to loopback, private, link-local or metadata addresses**, unless the operator opts in with an environment variable.
- The importer reports external links and images but **never fetches them** (impl., [decision 52](decisions.md)): an `http(s)` image stays a remote image that the reader's browser loads, like any remote image in a post; `//host`, `data:`, `file:` and other schemes are refused; the HTML report's attribute scan is report-only. Nothing in `services::import`, `services::media` or `render::markdown` opens a network connection.

### 4.11 Secrets and configuration

- Secrets come from environment variables or `*_FILE` variables (Docker secrets); they are never stored in the database or editable in the admin ([decision 26](decisions.md)).
- `SESSION_SECRET` (or `SESSION_SECRET_FILE`) must be at least 32 random bytes; startup fails in `split` and `single` mode if it is missing or too short (impl.).
- `Config`'s `Debug` output redacts secrets (impl.); secrets are never included in error contexts.
- `.env` files, databases and `data/` are git-ignored and must never be committed ([conventions §6](conventions.md#6-git-workflow)).

### 4.12 Logging and audit

- `tracing` logs never contain passwords, tokens, cookies, session IDs, `Authorization` headers or full request bodies. Log the user ID, not the username.
- Every state-changing admin action writes an `audit_log` row (user, action, target, details) in the same transaction as the change (impl. for setup, sign-in, sign-out, account changes, themes, HTML posts and imports). An import writes `post.created` with an `import` detail (upload name, entry, SHA-256, images stored, missing and external); analysing, adding images and cancelling change nothing durable and are not audited. `post.purged` counts the media removed.
- Sign-in successes and failures, password changes, theme installs, HTML post uploads, versions and rollbacks, and permanent deletes are always audited.

### 4.13 Data at rest and backups

- The data directory holds password hashes, session hashes and unpublished drafts. Backups must go to a **private** bucket; the install guide says so and recommends server-side encryption.
- Backup credentials need only write access to their own prefix where the provider supports it.
- Permanent deletion (trash purge) is explicit, confirmed and audited; nothing is auto-deleted.

### 4.14 Deployment

- Distroless image, non-root user, read-only root filesystem; only `/data` is writable (impl.).
- TLS is terminated by Caddy with automatic certificates; the app itself listens on HTTP inside the Docker network and must not be exposed directly to the internet.
- The admin host can be limited to known IP addresses in the Caddyfile (commented example in `deploy/Caddyfile.split`).
- Memory limit set in Compose so a runaway request cannot take down the host.

### 4.15 Supply chain

- `cargo-deny` checks licences, advisories (RustSec) and banned crates in CI (impl.).
- Dependabot updates Cargo, GitHub Actions and Docker base images monthly, one grouped PR each (impl.); cargo-deny also runs weekly on `main` for new advisories.
- The Rust toolchain is pinned ([decision 16](decisions.md)); `Cargo.lock` is committed.
- Admin JavaScript dependencies are installed with a lockfile (`npm ci`) in CI and Docker only; the runtime image has no Node.
- CI checks the licence of every JavaScript package that can reach `web/dist/`, including indirect ones (`npm --prefix web run licenses`, job "editor bundle"): only MIT, ISC, Apache-2.0, BSD-2-Clause, BSD-3-Clause and 0BSD are allowed, and any other licence fails the build (impl.). Build-only packages are exempt: those `web/package-lock.json` marks `dev` (reachable only from `devDependencies`, today esbuild and its platform binaries), which never reach the bundle. Everything bundled stays in `dependencies`, and a test fails if `web/src/` imports a package that is not listed there. esbuild's install script is allowed for its pinned version only (`allowScripts` in `web/package.json`).
- Each new dependency is justified in its PR; prefer crates that forbid `unsafe` or are widely audited.

## 5. Review checklist

Copy into the PR description when a change touches authentication, sessions, uploads, rendering, themes, routing or outbound requests.

- [ ] New state-changing routes use `POST` (or another non-`GET` method) and check CSRF and `Origin`.
- [ ] Permission checks are in the service, and there is a test for the forbidden case.
- [ ] All user-controlled text is escaped; no new `|safe` without a comment.
- [ ] New SQL uses bind parameters only.
- [ ] Upload or file-path handling cannot escape its directory (`..`, absolute paths, symlinks).
- [ ] Media: only exact `/media/<aa>/<sha256>.<ext>` names of real PNG/JPEG/GIF/WebP bytes (and their `-<w>.webp` variants) are stored or served, never SVG; metadata is removed before a file is linked into place; only the media job decodes images; served with `nosniff` and the sandbox CSP, never on the pages host; a purge or delete removes only files no row uses.
- [ ] No secrets, tokens or personal data in logs or error messages.
- [ ] Outbound requests have timeouts and size limits; user-supplied URLs are checked against private addresses.
- [ ] Response headers for new route groups match §4.6.
- [ ] Theme checks: both `check` commands and the upload share `fp_theme::check::check_zip`; no second validator, and no limit or policy copied out of `fp-theme`.
- [ ] This document is updated if a boundary or control changed.

## 6. Security tests

Security behaviour is tested like any other behaviour ([conventions §5](conventions.md#5-testing)). Each control gets at least one test that fails if the control is removed:

- host routing: admin routes are unreachable from the public and pages hosts; unknown hosts get `421` (impl.);
- HTML posts (impl.): isolation headers on every pages response in each mode; drafts, unpublished and trashed posts and older versions not served; page preview tokens (tampered, expired, too long, cross-kind); path traversal (`..`, `%2e%2e`, `%2f`, `%5c`, `\`, NUL, invalid UTF-8, a link out); the pages host serves nothing else; the post page CSP hash equals the listener bytes; the frame never has `allow-same-origin` (`tests/html_pages.rs`, `tests/public_html_posts.rs`);
- security headers on public and admin responses (impl.);
- `escape` and rendering of malicious input (impl. for `escape`);
- CSRF rejection, missing or foreign `Origin`, invalid sessions (impl.); expired sessions and preview tokens;
- zip fixtures with traversal paths, symlinks, absolute paths and high compression ratios in `tests/fixtures/import/`;
- media (impl.): exact names only, headers on every answer, the pages host never serves media, magic bytes against the extension, SVG refused, purge keeps media another post or an older revision uses, a failed confirm leaves no new file or post (`tests/media.rs`, `tests/posts.rs`, `tests/import.rs`); metadata removal per format with GPS gone, orientation kept and pixels unchanged (unit tests in `services::image_clean`), the pixel and allocation budgets, the attempts cap on a corrupt file, v0.2 files cleaned by the job (`services::variants`, `tests/media_variants.rs`), delete refused for an image used by a trashed post, an old revision or a cover, CSRF and session on the media API, and `srcset` only from the media table (`tests/admin_media.rs`, `tests/api_media.rs`, `tests/public_media.rs`, `tests/posts_cover.rs`);
- imports (impl.): session ids and other users' sessions, references that climb out of the bundle, raw HTML dropped, sizes and nesting refused, the upload slot held while a dropped request's work runs, a removal of purged files waiting for an open import transaction (`tests/import.rs`, `tests/admin_import.rs`, `tests/markdown.rs` and unit tests in `services::import` and `services::media`);
- rate limiting of login (impl.);
- the forbidden case of every permission check (from v0.4).

Fuzzing targets for the Markdown, zip and rich-text JSON parsers are planned with `cargo-fuzz`.

## 7. Handling vulnerabilities

1. Reports arrive through GitHub Private Vulnerability Reporting ([SECURITY.md](../SECURITY.md)); acknowledge within 7 days.
2. Fix in a private fork or a draft security advisory, with a test that reproduces the issue.
3. Release a patch version, publish the GitHub Security Advisory (with a CVE when relevant) and credit the reporter.
4. Add the entry under `Security` in `CHANGELOG.md` with upgrade instructions.
