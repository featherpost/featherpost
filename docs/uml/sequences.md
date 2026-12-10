# Sequence diagrams

One diagram per important flow. Participants use module names from the code. Only §1 is implemented today; the others are the agreed design.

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
        S->>S: argon2id verify (spawn_blocking)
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

## 3. Google sign-in (OIDC + PKCE)

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant W as web::admin::auth
    participant G as Google
    participant S as services::auth
    participant I as repo::user_identities
    A->>W: GET /admin/auth/google
    W->>W: create state, nonce, PKCE verifier (short-lived cookie)
    W-->>A: 303 to Google with state, nonce, code_challenge
    A->>G: sign in, consent
    G-->>A: 303 /admin/auth/google/callback?code&state
    A->>W: GET callback
    W->>W: compare state with cookie
    W->>G: exchange code + code_verifier
    G-->>W: ID token
    W->>S: sign_in_google(id_token, nonce)
    S->>S: verify signature, aud, nonce, email_verified
    S->>I: find (provider, subject) or match pre-approved email
    alt no matching user
        S-->>W: NotAllowed
        W-->>A: 403 "account not authorised"
    else user found and not disabled
        S-->>W: new session (as in §2)
        W-->>A: 303 /admin, Set-Cookie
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

`publish` publishes the current revision as it stands, so the handler saves the editor's content first (two transactions). Syncing `post_media` arrives with media (v0.3).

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

## 6. Import a folder or zip

Two requests: upload and analyse, then confirm ([states §2](states.md#2-import)).

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant B as Browser (fflate)
    participant W as web::admin::import
    participant I as import
    participant ST as storage
    participant S as services::posts
    A->>B: choose a folder or files
    B->>B: zip the folder in the browser
    B->>W: POST /admin/import (multipart, streamed)
    W->>ST: stream to data/tmp/import-uuid/ with size limit
    W->>I: analyse(uuid)
    I->>ST: safe extract (no .., absolute paths or symlinks, ratio check)
    I->>I: find entry file, parse links (comrak or lol_html)
    I-->>W: report (entry, images found or missing, skipped files)
    W-->>A: 303 /admin/import/uuid (report page)
    A->>W: POST /admin/import/uuid/confirm
    W->>I: confirm(user, uuid)
    I->>S: create draft (media imported, links rewritten)
    S-->>I: post id
    I->>ST: remove temp folder
    W-->>A: 303 /admin/posts/id/edit
```

## 7. Theme preview and activation

```mermaid
sequenceDiagram
    autonumber
    actor A as Admin
    participant AW as admin host: web::admin::themes
    participant TS as services::themes
    participant PW as public host: web::public
    participant RT as render::theme
    A->>AW: POST /admin/themes/name@ver/preview
    AW->>AW: sign token (30 min)
    AW-->>A: 303 https://blog.example.com/preview/theme/token
    A->>PW: GET /preview/theme/token
    PW->>TS: load_preview(name@ver)
    PW->>PW: verify signature and expiry
    PW-->>A: cookie fp_theme_preview (public host), 303 /
    A->>PW: GET / (preview cookie)
    PW->>RT: render with previewed theme, no cache
    RT-->>A: preview page
    A->>AW: POST /admin/themes/name@ver/activate
    AW->>TS: activate(user, "name@ver")
    TS->>TS: settings.active_theme, swap active theme, clear cache, audit
    AW-->>A: 303 /admin/themes "Activated"
```

## 8. Reader opens an HTML post (`split` mode)

```mermaid
sequenceDiagram
    autonumber
    actor R as Reader
    participant P as blog host: featherpost
    participant C as pages host: featherpost (web::pages)
    R->>P: GET /posts/my-demo
    P-->>R: theme page: iframe sandbox src=https://pages.example.com/42/v3/index.html + hashed listener; CSP frame-src pages host, script-src 'sha256-…'
    R->>C: GET /42/v3/index.html
    C->>C: post 42 published, not trashed, v3 current? path inside pages/42/v3/?
    C-->>R: page with resize.js injected before the closing body tag; CSP sandbox + frame-ancestors https://blog.example.com, immutable
    R->>C: GET /42/v3/app.js, style.css, images, /_featherpost/resize.js
    C-->>R: files (whole, Accept-Ranges: none)
    Note over R: In the browser, resize.js in the frame posts {featherpost: "height", value} to the parent page; the listener sets the frame height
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
        J->>D: wal_checkpoint(TRUNCATE)
        opt last run of this step 24 h ago or more
            J->>D: PRAGMA optimize
        end
        opt last run of this step 7 days ago or more
            J->>D: PRAGMA integrity_check (read pool)
        end
        Note over J,D: A failing step is logged and counted; the others still run.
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
    participant T as render::theme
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
    Note over R,PC: Any admin or API write that does not fail with a 4xx (5xx included), setup, the scheduler and a new year in the site time zone clear the whole cache; draft creation, autosave, preview links, logout and password, session and preference changes do not. In local mode only configured and loopback hosts are stored. 404s, /search and previews are never stored.
```
