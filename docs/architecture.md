# Architecture

## 1. Principles

1. **One process, one binary.** No Redis, no external database, no message queue.
2. **Read-mostly.** Public pages are cached as rendered HTML; a page view should cost almost no CPU.
3. **Never lose data.** Soft delete, revisions, backups before migrations.
4. **Nothing compiles on the server.** CI builds images; servers pull them.
5. **Untrusted content is isolated** by origin (see [system design §5](system-design.md#5-security-model)).

## 2. Code layout

Implemented (M0, M1) unless marked *(planned)*. Diagrams: [components](uml/components.md), [sequences](uml/sequences.md), [deployment](uml/deployment.md). Rules for where new code goes: [conventions §2](conventions.md#2-code-organization).

```
src/
├── main.rs            CLI (serve | migrate | healthcheck), tokio runtime, graceful shutdown, logging
├── lib.rs             module exports (integration tests use the library)
├── config.rs          Config from environment; DeployMode; host classification (Site)
├── db.rs              SQLite pools (1 writer, N readers), pragmas, migrations, pre-migration backup
├── app.rs             AppState; host-aware router; security headers; request tracing
├── healthcheck.rs     tiny HTTP client for `featherpost healthcheck` (image has no curl)
├── error.rs           AppError → HTTP response (generic text; details only in logs)
├── repo/              SQL per aggregate; settings.rs today
├── services/          business rules and transactions; ServiceError; settings.rs today
├── render/
│   ├── i18n.rs        admin string catalogs (en, vi), Accept-Language negotiation
│   └── admin.rs       admin minijinja environment, t() and asset_url(), embedded assets
└── web/
    ├── mod.rs         HTML helpers (temporary until the theme engine)
    ├── health.rs      GET /healthz
    ├── public.rs      public routes
    └── admin/         mod.rs (routes, page rendering), dashboard.rs, more.rs, assets.rs
(planned)
├── repo/, services/   posts, revisions, html_pages, media, tags, users, notifications, audit
├── render/            doc.rs (TipTap JSON → HTML), markdown.rs, sanitize.rs, theme.rs, fonts.rs
├── web/api/v1/        versioned JSON API used by the admin JavaScript (see api.md §6)
├── storage/           atomic file writes, safe zip extraction, disk usage
├── security/          passwords, sessions, CSRF, rate limits, OIDC, preview tokens
├── notify/            email (lettre), webhooks
├── jobs/              storage monitor, scheduler, maintenance
└── import/            bundle analysis and confirmation (Markdown and HTML)
migrations/            numbered SQL migrations, embedded at compile time
tests/                 HTTP integration tests (tower::ServiceExt::oneshot against the router)
templates/admin/       admin templates and locales/{en,vi}.toml, embedded in the binary
assets/admin/          admin CSS and fonts (Be Vietnam Pro, OFL-1.1), embedded in the binary
themes/                built-in themes (planned)
web/                   admin JavaScript sources: TipTap editor, bundled with esbuild in CI/Docker (planned)
```

## 3. Layers

```
HTTP → tower middleware (trace, security headers, [session, CSRF, rate limit, body limit])
     → handlers (web::public / web::admin): parse input, call a service, render
     → services: rules, transactions, permission checks, audit
     → repo (sqlx) · storage (fs) · render
```

Rules:
- Handlers never run SQL directly: they call `services/`, which call `repo/`.
- Permission checks live in services, not only in handlers.
- Blocking or CPU-heavy work (zip extraction, image processing, hashing) runs in `tokio::task::spawn_blocking`, behind a semaphore of 1 for image work.

## 4. Request flow

```
request ─► Router
            ├─ /healthz                       (any host)
            └─ fallback: dispatch(Host)
                 ├─ Site::Public   → public router        (split, PUBLIC_HOST)
                 ├─ Site::Admin    → admin router          (split, ADMIN_HOST; "/" → /admin)
                 ├─ Site::Combined → public + admin router (single / local)
                 └─ Site::Unknown  → 421 Misdirected Request
```

Admin responses carry `X-Robots-Tag: noindex, nofollow` and `Content-Security-Policy: default-src 'self'; frame-ancestors 'none'; base-uri 'self'`. All responses carry `X-Content-Type-Options: nosniff` and a referrer policy.

## 5. State

```rust
pub struct AppState {
    pub cfg: Arc<Config>,
    pub db: Db,                 // read pool (4, read-only) + write pool (1)
    // planned:
    // themes: Arc<ThemeEngine>,         ArcSwap<minijinja::Environment>, hot-swapped on activation
    // page_cache: moka::future::Cache,  rendered public HTML, ~32 MB cap, cleared on content/theme change
    // notifier, storage, …
}
```

Runtime: multi-threaded tokio with `WORKER_THREADS` (default 2).

## 6. Pipelines (planned)

### 6.1 Publishing a rich-text post
`content_json` from TipTap → validate against the node schema → `render::doc` (allow-listed nodes, marks, attributes; URL schemes `https`/`mailto`) → ammonia → store revision with `body_html`, `body_text`, `fonts_used` → sync `post_media` → update FTS → audit → clear page cache.

### 6.2 Import (folder, zip, `.md`, `.html`)
Browser zips folders (fflate) → `POST /admin/import` streams to `data/tmp/import-<uuid>/` → safe extraction → NFC-normalise names → detect entry file → filter allowed extensions → analyse links (Markdown: comrak AST; HTML: lol_html) → report → `POST /admin/import/{uuid}/confirm` creates a draft. Unconfirmed imports expire after 24 hours.

### 6.3 Theme activation
Upload → manifest check → compile → render fixtures → install under `data/themes/<name>/<version>/` → preview via signed token on the public host → activate: update `settings.active_theme`, swap the minijinja environment, clear the cache, audit.

## 7. Background jobs (planned)

| Job | Interval | Purpose |
|-----|----------|---------|
| storage_monitor | 10 min (+ before uploads) | disk and quota levels, notifications with hysteresis |
| scheduler | 1 min | publish scheduled posts |
| maintenance | hourly / daily | WAL checkpoint, expired sessions and imports, `PRAGMA integrity_check` weekly |

## 8. Errors and logging

- `anyhow` at the edges (CLI, startup); typed errors (`thiserror`) in services once they exist; handlers map errors to status codes and never leak internals.
- `tracing` everywhere; `LOG_FORMAT=json` in containers. Never log secrets, passwords, tokens or full request bodies.

## 9. Build and deployment

- Multi-stage Dockerfile: cargo-chef dependency cache → release build → distroless `cc-debian12:nonroot` (≈30–40 MB image).
- Toolchain pinned in `rust-toolchain.toml` (Rust 1.100); keep `Cargo.toml` `rust-version` and the Dockerfile tag in sync.
- CI: fmt, clippy (`-D warnings`), tests, cargo-deny, Docker smoke test. Release: multi-arch image on native runners → GHCR.
