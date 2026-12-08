# HTTP API & CLI

Featherpost is primarily server-rendered HTML. This document lists every route, the hosts that serve it and its contract. **(impl.)** = implemented, otherwise planned.

## 1. Hosts

| Mode | Public routes | Admin routes | HTML posts |
|------|---------------|--------------|------------|
| `split` | `PUBLIC_HOST` | `ADMIN_HOST` (`/` redirects to `/admin`) | `PAGES_HOST`, served by the reverse proxy |
| `single` | `PUBLIC_HOST` | `PUBLIC_HOST/admin…` | `PUBLIC_HOST/p/…`, served by the reverse proxy with CSP sandbox |
| `local` | any host | any host `/admin…` | `/p/…` |

Requests to other hosts get `421 Misdirected Request`. `/healthz` answers on every host.

## 2. Common behaviour

| Item | Contract |
|------|----------|
| Security headers (impl.) | `X-Content-Type-Options: nosniff`, `Referrer-Policy: strict-origin-when-cross-origin` on all responses; admin adds `X-Robots-Tag: noindex, nofollow` and a strict CSP |
| Forms (planned) | `application/x-www-form-urlencoded` or `multipart/form-data`; every state-changing request needs a CSRF token (form field `_csrf` or header `X-CSRF-Token` for htmx) |
| JSON endpoints (planned) | `application/json`; errors as `{"error": {"code": "slug_taken", "message": "…"}}` |
| Status codes | `200` OK, `201` created, `303` after form POST, `400` validation, `401` not signed in, `403` no permission / bad CSRF, `404`, `409` conflict, `413` too large, `421` wrong host, `422` invalid upload, `429` rate limited, `507` storage full, `503` unhealthy |

## 3. Health

### `GET /healthz` (impl.)
Checks that the database answers.

```json
200 {"status": "ok", "version": "0.1.0"}
503 {"status": "error", "version": "0.1.0"}
```

## 4. Public routes

| Method | Path | Description |
|--------|------|-------------|
| GET | `/` (impl., placeholder page) | Post list, newest first |
| GET | `/page/{n}` | Pagination |
| GET | `/posts/{slug}` | Post page (text post rendered, HTML post framed in an iframe) |
| GET | `/tags/{slug}` | Posts by tag |
| GET | `/search?q=` | Full-text search (not cached) |
| GET | `/feed.xml`, `/sitemap.xml`, `/robots.txt` | Feeds and crawling |
| GET | `/assets/{theme}/{path}` | Theme assets, `Cache-Control: immutable` with hashed names |
| GET | `/media/{path}` | Media files (served by the reverse proxy) |
| GET | `/_preview?token=` | Exchange a signed preview token for a preview cookie on the public host |

## 5. Admin routes

All under `/admin`. Require a session unless noted.

| Path | Methods | Description |
|------|---------|-------------|
| `/admin` (impl., placeholder) | GET | Dashboard |
| `/setup?token=` | GET, POST | First-run wizard; one-time token printed in the logs; no session |
| `/admin/login`, `/admin/logout` | GET, POST | Password sign-in (rate limited), sign-out |
| `/admin/auth/google`, `/admin/auth/google/callback` | GET | Google sign-in (OIDC + PKCE) |
| `/admin/account` | GET, POST | Password, linked Google account |
| `/admin/posts` (+ `/new`, `/{id}/edit`, `/{id}/revisions`, `/{id}/publish`, `/{id}/delete`) | GET, POST | Rich-text posts |
| `/admin/posts/{id}/autosave` | POST (JSON) | Autosave draft (overwrites the autosave revision) |
| `/admin/html` (+ `/{id}/versions`, `/{id}/rollback/{v}`) | GET, POST | HTML posts |
| `/admin/import` (+ `/{uuid}`, `/{uuid}/confirm`, `/{uuid}/cancel`) | GET, POST | Upload `.md`/`.html`/folder/zip → report → draft |
| `/admin/media` | GET, POST | Media library, image upload |
| `/admin/trash` | GET, POST | Restore or permanently delete |
| `/admin/themes` (+ `/upload`, `/{name}@{ver}/activate`, `/preview`, `/options`, `/export`, `/delete`) | GET, POST | Themes |
| `/admin/themes/store` | GET, POST | Community theme store (v0.4) |
| `/admin/storage` (+ `/cleanup/{tool}`) | GET, POST | Usage and cleanup tools |
| `/admin/notifications` | GET, POST | Notifications |
| `/admin/settings`, `/admin/users`, `/admin/audit` | GET, POST | Settings, users, audit log |

## 6. CLI

```
featherpost [serve]                 run the server (default)
featherpost migrate                 apply migrations and exit                       (impl.)
featherpost healthcheck             exit 0 if GET /healthz on BIND_ADDR returns 200 (impl.)
featherpost create-admin --email …  create an administrator                          (planned)
featherpost restore-check           verify the latest backup                         (planned)
featherpost theme check|dev|pack    theme author tools                               (planned)
featherpost --version | --help
```

## 7. Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `DEPLOY_MODE` | `local` | `split`, `single`, `local` |
| `PUBLIC_HOST`, `ADMIN_HOST`, `PAGES_HOST` | none | required in `split`; `PUBLIC_HOST` required in `single` |
| `BIND_ADDR` | `0.0.0.0:3000` | listen address |
| `DATA_DIR` | `./data` (`/data` in Docker) | data root |
| `DATABASE_PATH` | `$DATA_DIR/featherpost.db` | SQLite file |
| `WORKER_THREADS` | `2` | tokio worker threads (min 1) |
| `LOG_FORMAT` | text (`json` in Docker) | log output format |
| `RUST_LOG` | `info,tower_http=info,sqlx=warn` | log filter |

Planned: `SESSION_SECRET(_FILE)`, `GOOGLE_CLIENT_ID/SECRET`, alert senders (`SMTP_URL`, `SMTP_FROM`, `TELEGRAM_BOT_TOKEN`; recipients are set in admin Settings), backup storage adapter (`BACKUP_*`), upload limits, `THEME_STORE_ENABLED`, `THEME_STORE_URL`, Litestream variables.
