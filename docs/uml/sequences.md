# Sequence diagrams

One diagram per important flow. Participants use module names from the code. All of these flows are implemented.

## 1. Request dispatch by host (impl.)

```mermaid
sequenceDiagram
    autonumber
    actor B as Browser
    participant C as Caddy
    participant R as app::router
    participant Cfg as Config
    participant H as web::public / web::admin
    B->>C: GET https://blog.example.com/
    C->>R: GET / (Host: blog.example.com)
    alt path is /healthz
        R->>R: web::health::healthz
        R-->>C: 200 or 503 JSON
    else any other path
        R->>Cfg: classify(Host)
        Cfg-->>R: Site::Public
        R->>H: public router
        H-->>R: 200 HTML
        R->>R: add security headers
        R-->>C: response
    end
    C-->>B: response (TLS, compressed)
```

An unknown host gets `421` at step 5 and no handler runs.

## 2. Password sign-in (impl.)

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant W as web::admin::auth
    participant RL as security::rate_limit
    participant S as services::auth
    participant U as repo::users
    participant SS as repo::sessions
    participant AU as repo::audit
    A->>W: POST /admin/login (username, password, _csrf)
    W->>W: check Origin and CSRF token (403 if wrong)
    W->>RL: check(client ip, username)
    alt too many failures
        RL-->>W: limited
        W-->>A: 429 form, try again in N min
    else allowed
        W->>S: sign_in(username, password)
        S->>U: find_by_username
        U-->>S: user or none
        S->>S: argon2id verify (dedicated argon2 thread)
        alt wrong username or password
            S->>AU: login_failed
            S-->>W: InvalidCredentials
            W->>RL: fail(ip, username)
            W-->>A: 200 form with one generic error
        else ok
            S->>SS: delete old session, insert sha256(new id)
            S->>AU: login_succeeded (same transaction)
            S-->>W: session id
            W->>RL: succeed(ip, username)
            W-->>A: 303 to safe next (default /admin), Set-Cookie __Host-session
        end
    end
```

## 3. Google sign-in, invite and link (OIDC + PKCE)

One callback serves three purposes. Each starts with a POST that carries the CSRF token.

```mermaid
sequenceDiagram
    autonumber
    actor P as Person
    participant W as web::admin::google
    participant G as Google
    participant S as services (user_identities, accounts)
    participant I as repo::user_identities
    P->>W: POST /admin/auth/google (signin) or /admin/invite/{token}/google (invite) or /admin/settings/account/google/link (link)
    W->>W: create state, nonce, PKCE verifier, signed Lax cookie (10 min)
    W-->>P: 303 to Google with state, nonce, code_challenge
    P->>G: sign in, consent
    G-->>P: 303 /admin/auth/google/callback?code&state
    P->>W: GET callback
    W->>W: rate limit per IP, compare state with the cookie, delete it
    W->>G: exchange code + code_verifier (TLS)
    G-->>W: ID token
    W->>W: check iss, aud, exp, nonce, sub, email_verified (signature not checked)
    alt signin
        W->>S: sign_in(claims)
        S->>I: find (google, sub)
        alt unlinked or locked
            S-->>W: refused (audited without the email)
            W-->>P: notice cookie (Lax, 60 s), 303 /admin/login
            P->>W: GET /admin/login
            W-->>P: sign-in page with the message, notice cleared
        else linked and active
            S-->>W: new session (as in §2)
            W-->>P: 303 next, Set-Cookie
        end
    else invite
        W->>S: check the invite is live, its email equals the token's, sub unlinked
        alt wrong Google account
            W-->>P: notice cookie (Lax, 60 s), 303 /admin/invite/resume
            P->>W: GET /admin/invite/resume
            W-->>P: invite page, try another account, notice cleared
        else accepted
            W-->>P: setup cookie (Lax, 10 min), 303 /admin/invite/resume
            P->>W: POST /admin/invite/resume (name, username, password)
            W->>S: create user, link identity, use up the invite, sign in (one transaction)
            W-->>P: 303 /admin
        end
    else link
        W->>S: link(sub) for the signed-in user
        S->>I: insert
        W-->>P: 303 Settings with a notice
    end
```

## 4. Autosave through the versioned API

The editor calls the JSON API ([api.md §6](../api.md#6-json-api-versioned)). It waits 2 seconds after the last change and retries after 2, 5, 15 and 30 seconds on a network error or a 500 (`network`, `internal`). While it waits to retry, the text is copied to `localStorage` (`featherpost:draft:42`), again after each pause in typing, so it survives a closed tab. Every other code stops autosave: `unauthenticated` and `csrf` (the text is kept on this device after each pause in typing and when the page is left; focusing the tab again, e.g. after signing in in another tab, tries once more), `too_large`, `invalid_content`, `invalid_input`, `conflict` and `bad_request` (each with its own message; the next edit tries once more), `in_trash`, `not_found` and any code the editor does not know (they stay stopped until the page is reloaded). An answer that is not JSON (a reverse proxy's page) is read from its HTTP status: 413 `too_large`, 401 `unauthenticated`, 403 `csrf`, other 4xx `bad_request`, 5xx retry.

```mermaid
sequenceDiagram
    autonumber
    participant E as Editor (TipTap, browser)
    participant V as web::api::v1::posts
    participant S as services::posts
    participant RD as render::doc
    participant P as repo::posts
    E->>V: POST /api/v1/posts/42/autosave {title, content_json} + X-CSRF-Token
    V->>V: check session, CSRF, Origin, then parse the body
    alt no valid session
        V-->>E: 401 {"error": {"code": "unauthenticated"}}
        E->>E: copy the text to localStorage featherpost:draft:42, offer to restore it
    else CSRF or Origin check fails
        V-->>E: 403 {"error": {"code": "csrf"}}
        E->>E: copy the text to localStorage featherpost:draft:42, offer to restore it
    else session and CSRF ok
        V->>S: autosave(user, post_id, title, content_json)
        S->>RD: validate node schema
        alt document over 2 MiB
            RD-->>S: TooLarge
            S-->>V: InvalidInput(error.post_content_too_large)
            V-->>E: 413 {"error": {"code": "too_large"}}
        else invalid document
            RD-->>S: error
            S-->>V: InvalidInput
            V-->>E: 422 {"error": {"code": "invalid_content"}}
        else valid
            S->>P: upsert autosave revision (is_autosave = 1)
            P-->>S: saved_at
            S-->>V: ok
            V-->>E: 200 {saved_at}, API-Version: 1
        end
    end
```

Autosave does not create a new revision each time, does not touch the page cache and is not audited. Every response, errors included, carries `API-Version: 1`. Submitting the editor form waits for a running autosave first and ignores a second click while it is under way. It also copies the text to `featherpost:draft:42` first; the copy is removed only when the page that comes back is where a form save lands (`?saved=` of a form action, not `restored`, or `?notice=`) and shows a newer revision than the one the form was sent from, so an expired session, a network or a proxy error keeps it. The editor then takes `saved` and `notice` out of the address. A local copy records the revision it was made from and is offered while no newer revision exists (no clock comparison). A copy offered for restore is kept under `featherpost:offer:42` until Restore or Discard and offered again, before any newer copy, on the next open if neither was clicked. A new post's copies move from the `new` keys to the post's id once it is created; the moved local copy counts as made from the post's first revision, so it is still offered on the next open. If an autosave the form submit cancelled then fails signed out or offline, its text is kept on this device too. Leaving with changed summary, slug, tags or schedule time (saved only by the form) asks for confirmation.

## 5. Publish a rich-text post

`publish` publishes the current revision as it stands, so the handler saves the editor's content first (two transactions). The save also adds `post_media` rows for any `/media/…` image it uses (impl.).

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant W as web::admin::posts
    participant S as services::posts
    participant RD as render::doc + sanitize
    participant P as repo::posts
    participant AU as repo::audit
    participant PC as page cache
    A->>W: POST /admin/posts/42/publish (_csrf, editor content)
    W->>S: save(user, 42, draft)
    S->>RD: render content_json
    RD-->>S: body_html, body_text, fonts_used
    S->>P: BEGIN, insert revision, set current_revision_id
    S->>P: drop autosave, sync post_tags, posts_fts, COMMIT
    W->>S: publish(user, 42)
    S->>P: BEGIN, check not trashed, status, title
    S->>P: slug from title if missing
    S->>P: status = published, published_at = now
    S->>AU: post.published
    S->>P: COMMIT
    S-->>W: ok
    W->>PC: clear (cache-clear layer: non-GET, not 4xx)
    W-->>A: 303 /admin/posts/42/edit with "Published" message
```

## 6. Import a folder or zip (impl.)

Upload and analyse, then (optionally) add missing images, then confirm ([states §2](states.md#2-import)). Every step that writes takes the app-wide upload slot, held until its blocking work ends.

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant B as Browser (import.js, fflate)
    participant W as web::admin::import
    participant I as services::import
    participant FS as DATA_DIR/tmp/import-id
    participant M as services::media
    participant S as services::posts
    A->>B: drop or pick a folder or files
    B->>B: zip them (keep sub-folders, skip unknown types)
    B->>W: POST /admin/import (_csrf, target, skipped, file)
    W->>W: take the upload slot before the body
    W->>I: new_session
    W->>FS: stream the body to upload.zip (count, hash, 100 MiB cap)
    W->>I: start(permit, session, upload, target)
    I->>FS: list the zip, choose kind and entry, unpack .md and images
    I->>I: convert (render::markdown), resolve images, check them, GPS
    I->>FS: report.json
    W-->>A: 303 /admin/import/id (report)
    opt missing images
        A->>W: POST /admin/import/id/files (image or zip)
        W->>I: add_files: place by file name, rebuild the report
    end
    A->>W: POST /admin/import/id/confirm
    W->>I: confirm(permit, id)
    I->>M: store_file for each image (content-addressed)
    I->>S: one transaction: media upsert, re-copy a missing file, create_imported, post_media, audit
    I->>FS: meta.json state confirmed, remove the rest
    W-->>A: 303 /admin/posts/id/edit?saved=imported&stored=N&missing=M
```

An HTML bundle takes the same steps; its confirm calls `html_posts::create_from_path` with the chosen entry and opens `/admin/posts/{id}/html?saved=imported`. Confirm runs in its own task, so a client that disconnects does not stop it; a second confirm of the same session waits for the slot and then returns the same post.

For the About page (`target=about`) only the end differs (the portfolio, `target=portfolio`, is the same without the other kind):

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant W as web::admin::import
    participant I as services::import (own task)
    participant P as posts::special / html_posts::put_page
    participant C as Page cache
    A->>W: POST /admin/import/id/confirm
    W->>I: confirm(permit, id)
    I->>I: load the session (owner and BlogManage, else 404)
    I->>P: one write transaction, on the page as it is now
    alt page of the same kind
        P->>P: new revision or HTML version
    else other kind, or no page yet
        P->>P: take_over: old page to the trash as about_old, new page gets its title, status and date
    end
    P->>P: source in about_page, audit, commit
    I->>C: clear
    I->>I: meta.json state confirmed
    W-->>A: 303 /admin/blog/about?saved=replaced
```

Two confirms at once run one after the other; the later one replaces the content of the earlier.

The screen then publishes the page. The portfolio's also keeps its PDF: the disk is checked before the upload is stored, and a refused file leaves the old PDF in place:

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant W as web::admin::portfolio
    participant T as DATA_DIR/tmp/upload
    participant S as services::portfolio
    participant P as services::posts
    participant C as Page cache
    A->>W: POST /admin/portfolio/publish
    W->>S: publish(page id)
    Note over S: refused (422) in split mode without PORTFOLIO_HOST
    S->>P: publish_portfolio(page id)
    W->>C: clear (middleware, every admin write)
    W-->>A: 303 ?saved=published (the portfolio's address answers)
    A->>W: POST /admin/portfolio/pdf (_csrf, file)
    W->>T: stream the file (disk gate, 10 MiB cap)
    W->>S: set_pdf(name, path)
    alt not a PDF, or too large
        S-->>W: Refused(key)
        W-->>A: 422, the reason in the PDF card
    else
        S->>S: copy to pages/cv/sha256.pdf, row and audit, remove the old file
        W-->>A: 303 ?saved=pdf#cv-pdf
    end
    W->>T: remove the temporary file
```

## 6a. Purge a post with stored images (impl.)

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant S as services::posts
    participant R as repo::media
    participant D as db write connection
    participant FS as DATA_DIR/media
    A->>S: purge(id) (post in the trash)
    S->>D: BEGIN
    S->>R: release_for_purge: delete the post's post_media rows,<br/>then media rows no other post uses (paths returned)
    S->>D: delete the post, audit post.purged (media_removed), COMMIT
    S->>D: acquire the write connection
    loop each released path
        S->>R: path_in_use(path)?
        alt no row names it
            S->>FS: unlink
        else an import stored the same bytes meanwhile
            S->>S: keep the file
        end
    end
    S->>D: release
```

## 6b. Reset to defaults (impl.)

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant W as web::admin::site_reset
    participant S as services::site_reset
    participant V as Views (page view counter)
    participant D as db write connection
    participant FS as DATA_DIR/themes
    A->>W: POST /admin/settings/reset (_csrf, confirmation word)
    W->>S: reset(actor, word)
    S->>S: require_admin (else 404)
    S->>V: hold writes (a flush in progress finishes first)
    S->>D: BEGIN IMMEDIATE
    alt backup or cleanup running
        S-->>W: error.reset_busy (422)
    else backup place set and last backup older than the content
        S-->>W: error.reset_needs_backup (422)
    else word is not the blog name in capitals, without accents or spaces
        S-->>W: error.reset_title (422)
    else
        S->>D: delete allowlisted settings, themes rows, site images,<br/>view tables, notifications, audit log (but earlier site.reset rows)
        S->>D: audit site.reset (what went), bump content_version, COMMIT
        S->>S: active theme = built-in, no preview
        S->>V: drop pending views, release
        loop each uploaded theme
            S->>FS: remove its folder (failure logged, left for Orphan files)
        end
        S->>S: clear the page cache
        S-->>W: Cleared
        W-->>A: 303 /admin/settings/system?saved=reset
    end
```

## 7. Theme preview and activation

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant AW as admin host: web::admin::themes
    participant TS as services::themes
    participant PW as public host: web::public
    participant RT as fp_theme (theme render)
    A->>AW: POST /admin/themes/name@ver/preview
    AW->>AW: sign token (30 min)
    AW-->>A: 303 https://blog.example.com/preview/theme/token
    A->>PW: GET /preview/theme/token
    PW->>PW: check the MAC and expiry
    PW->>TS: load_preview(name@ver)
    PW-->>A: cookie fp_theme_preview (public host), 303 /
    A->>PW: GET / (preview cookie)
    PW->>RT: render with previewed theme, no cache
    RT-->>A: preview page
    A->>AW: POST /admin/themes/name@ver/activate
    AW->>TS: activate(user, "name@ver")
    TS->>TS: settings.active_theme, swap active theme, clear cache, audit
    AW-->>A: 303 /admin/blog/theme "Activated"
```

## 8. Reader opens an HTML post (`split` mode)

```mermaid
sequenceDiagram
    autonumber
    actor R as Reader
    participant P as blog host: featherpost
    participant C as pages host: featherpost (web::pages)
    R->>P: GET /posts/my-demo
    P-->>R: theme page: iframe sandbox src=https://pages.example.com/42/v3/index.html + hashed listener, CSP frame-src pages host and script-src 'sha256-…'
    R->>C: GET /42/v3/index.html
    C->>C: post 42 published, not trashed, v3 current? path inside pages/42/v3/?
    C-->>R: page with resize.js injected before the closing body tag, CSP sandbox + frame-ancestors https://blog.example.com, max-age=300
    R->>C: GET /42/v3/app.js, style.css, images, /_featherpost/resize.js
    C-->>R: files (whole, Accept-Ranges: none)
    Note over R: In the browser, resize.js in the frame posts {featherpost: "height", value} to the parent page, and the listener sets the frame height
    Note over R,C: The listener accepts only its own frame's messages and clamps to 300–20 000 px. Framed scripts run in an opaque origin and cannot read blog or admin cookies.
```

## 9. Scheduler publishes due posts (impl.)

```mermaid
sequenceDiagram
    autonumber
    participant J as jobs::scheduler
    participant S as services::posts
    participant P as repo::posts
    participant PC as page cache
    loop every minute
        J->>S: publish_due(now)
        S->>P: select status = scheduled, published_at <= now, deleted_at IS NULL
        P-->>S: posts
        opt at least one post
            S->>P: status = published (one transaction)
            S->>S: audit as system
            S->>PC: clear
        end
    end
```

## 9a. Maintenance run (impl.)

```mermaid
sequenceDiagram
    autonumber
    participant J as jobs::maintenance
    participant S as services::auth
    participant D as db (write and read pools)
    loop every hour (first run 60 s after start)
        J->>S: purge_expired_sessions(now)
        S->>D: delete expired and idle sessions
        J->>J: staging::sweep_temp: .tmp-* folders over 1 h old in pages/, themes/, media/, tmp/
        J->>J: import::sweep: import sessions over 24 h old in tmp/
        J->>D: delete notices, dead account links and backup runs over 90 days old
        J->>D: wal_checkpoint(TRUNCATE)
        opt last run of this step 24 h ago or more
            J->>D: delete old audit rows (sign-in failures 90 days, the rest six months) and referrers over 400 days
            J->>D: PRAGMA optimize
        end
        opt last run of this step 7 days ago or more
            J->>D: PRAGMA integrity_check (read pool), a critical notice when it fails
        end
        Note over J,D: A failing step is logged and counted, the others still run.
    end
```

## 9b. Heartbeat (impl.)

Only when `HEARTBEAT_URL` is set: the server tells an outside monitor it is alive; the monitor alerts the owner when the pings stop.

```mermaid
sequenceDiagram
    autonumber
    participant J as jobs::heartbeat
    participant H as services::health
    participant D as db (read pool)
    participant T as DATA_DIR/tmp
    participant B as services::heartbeat
    participant M as outside monitor
    participant O as owner
    loop 30 s after start, then every HEARTBEAT_INTERVAL_MINUTES
        J->>H: check(db, tmp_dir)
        H->>D: SELECT 1
        H->>T: write and remove .healthz-{n}
        H-->>J: ok, or database / disk
        alt healthy
            J->>B: POST HEARTBEAT_URL "ok"
        else database or disk
            J->>B: POST HEARTBEAT_URL/fail "database" or "disk"
        end
        B->>M: one try, 10 s limit, no redirect
        Note over J,B: A ping that fails is logged without the URL, and the next beat is the retry.
    end
    opt no ping within the period and grace time, or a /fail ping
        M-->>O: alert by email, Telegram or another channel
    end
```

## 10. Reader views a page (impl.)

```mermaid
sequenceDiagram
    autonumber
    actor R as Reader
    participant W as web::public (cache layer)
    participant PC as page cache
    participant H as page handler
    participant S as services
    participant T as fp_theme (theme render)
    R->>W: GET /posts/my-post (If-None-Match?)
    W->>PC: get(host + path)
    alt cache hit
        PC-->>W: body, ETag
        alt If-None-Match equals ETag
            W-->>R: 304, ETag, CSP
        else
            W-->>R: 200, Cache-Control: no-cache, ETag, CSP
        end
    else cache miss
        W->>H: request without If-None-Match
        H->>S: published_by_slug, neighbours, site settings
        S-->>H: post data (published, not trashed only)
        H->>T: render post.html
        T-->>H: HTML
        H-->>W: 200 page
        W->>PC: insert if no clear happened meanwhile and room is left
        alt If-None-Match equals ETag
            W-->>R: 304
        else
            W-->>R: 200, ETag, CSP
        end
    end
    Note over R,PC: Any admin or API write that does not fail with a 4xx (5xx included), setup, the scheduler and a new year in the site time zone clear the whole cache. Writes that change nothing the blog shows do not (the list is web::middleware::keeps_page_cache). In local mode only configured and loopback hosts are stored. 404s, /search and previews are never stored.
```
