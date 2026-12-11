# Featherpost 🪶

**A lightweight, self-hosted blog engine.** One container, SQLite, an admin panel, switchable themes, and first-class static HTML posts.

[Tiếng Việt](README.vi.md)

> ⚠️ **Status: v0.1.0 (alpha).** The first release: editor, admin dashboard, public blog with a default theme (English and Vietnamese), tags, search, RSS, sitemap, scheduled publishing and previews, and Docker packaging in three deployment modes. Uploading themes, a theme kit for theme authors, static HTML posts and importing Markdown or HTML (a file, a folder or a zip, with a report before the draft is created; images are stored and shown where they appear) are on `main` for v0.2. Work on v0.3 has started with images: an images library (upload, alt text, where each image is used), images in the editor (pick, paste or drop) and as a post's cover, the GPS location and camera data removed from every stored image, and smaller WebP sizes served to phones. It is alpha software: do not use it for important sites yet.

## Why Featherpost?

| | WordPress | Ghost | Static site generators | **Featherpost** |
|---|---|---|---|---|
| Runtime | PHP + MySQL | Node + MySQL | none (build step) | **one Rust binary + SQLite** |
| Admin panel | ✅ | ✅ | ❌ | ✅ |
| Switch theme from admin | ✅ | ✅ | ❌ | ✅ |
| Standalone HTML posts | workaround | workaround | ✅ | ✅ sandboxed on their own origin |
| Target hardware | 1 GB+ RAM | 1 GB+ RAM | anything | **small VPS, Raspberry Pi** |

Goals: small memory footprint, no external database, safe defaults, no telemetry, and your data stays portable.

## Quick start (local, for trying it out)

```bash
docker run --rm -p 3000:3000 -v featherpost-data:/data ghcr.io/featherpost/featherpost:0.1
# open http://localhost:3000 and http://localhost:3000/admin
```

Or from source (Rust 1.100+):

```bash
npm --prefix web ci && npm --prefix web run build   # editor bundle; needs Node 24
cargo run
# DATA_DIR defaults to ./data, BIND_ADDR to 0.0.0.0:3000, DEPLOY_MODE to local
```

Building the editor bundle needs Node 24; without it `cargo run` still works (a stub is embedded and `cargo` prints a warning), but the editor does not load.

### First run

While no account exists, Featherpost prints a one-time link in its log:

```
first-run setup: open /admin/setup?token=… on the admin host
```

Open it on the admin host (`http://localhost:3000/admin/setup?token=…` locally) to create the administrator and name the site. The link stops working once the account exists. Prefer the command line? Run `fpost create-admin --username you` and type the password (see [CLI](#cli)).

## Deploying on a server

Featherpost supports three deployment modes (`DEPLOY_MODE`):

| Mode | Hosts | Isolation | Use when |
|------|-------|-----------|----------|
| `split` *(recommended)* | `blog.`, `admin.`, `pages.` | full: three separate origins | you control DNS for a domain |
| `single` | one host (`/admin`, `/p/`) | HTML posts sandboxed with CSP; theme JavaScript disabled | you only have one hostname |
| `local` | any (HTTP) | HTML posts sandboxed with CSP as in `single`; no TLS, for testing only | localhost or LAN |

```bash
mkdir featherpost && cd featherpost
# copy deploy/docker-compose.yml, deploy/Caddyfile.split (or .single) and deploy/.env.example here
cp .env.example .env && $EDITOR .env        # set DEPLOY_MODE, hosts, SESSION_SECRET, ACME_EMAIL, DATA_PATH
sudo mkdir -p /srv/featherpost/data && sudo chown -R 65532:65532 /srv/featherpost/data
docker compose up -d
docker compose logs featherpost | grep setup   # the one-time /admin/setup?token=… link
```

Caddy obtains HTTPS certificates automatically. Already running Nginx, Traefik or a Cloudflare Tunnel? Use `deploy/docker-compose.no-proxy.yml`.

## Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `DEPLOY_MODE` | `local` | `split`, `single` or `local` |
| `PUBLIC_HOST` / `ADMIN_HOST` / `PAGES_HOST` | none | Hostnames (required in `split`; `PUBLIC_HOST` required in `single`) |
| `DATA_DIR` | `./data` (`/data` in Docker) | Database, media, pages, themes, backups |
| `DATABASE_PATH` | `$DATA_DIR/featherpost.db` | SQLite database file |
| `BIND_ADDR` | `0.0.0.0:3000` | Listen address |
| `WORKER_THREADS` | `2` | Async worker threads |
| `MEDIA_DECODE_BUDGET_MIB` | `180` | Memory (MiB, 64 to 4096) the pixels of one image may take while its smaller sizes are made. The default fits a 256 MiB container; use about 300 for 512 MiB. Pictures over 40 MP get no smaller sizes whatever the value |
| `LOG_FORMAT` | text (`json` in Docker) | `json` for structured logs |
| `RUST_LOG` | `info` | Log filter |
| `SESSION_SECRET` / `SESSION_SECRET_FILE` | none | Signing key of at least 32 bytes, required in `split` and `single` (`openssl rand -hex 32`) |
| `SMTP_URL` | none | Mail server for alert emails: `smtps://user:pass@host:465` (TLS) or `smtp://user:pass@host:587` (STARTTLS, required). Percent-encode special characters in the user and password. An invalid value stops startup |
| `SMTP_FROM` | none | Sender of alert emails, `alerts@example.com` or `Blog <alerts@example.com>`; email alerts need both `SMTP_URL` and `SMTP_FROM` |
| `TELEGRAM_BOT_TOKEN` | none | Bot token for Telegram alerts (from @BotFather) |
| `GOOGLE_CLIENT_ID` / `GOOGLE_CLIENT_SECRET` | none | OAuth client of the Google Drive backup destination; set both or neither |
| `BACKUP_S3_ENDPOINT` | none | S3-compatible backup endpoint, `https://...` (plain `http://` only to localhost, 127.0.0.1 or [::1]). The S3 destination needs `BACKUP_S3_ENDPOINT`, `BACKUP_S3_BUCKET`, `BACKUP_S3_ACCESS_KEY` and `BACKUP_S3_SECRET_KEY`; with any of them missing it is off |
| `BACKUP_S3_BUCKET` / `BACKUP_S3_ACCESS_KEY` / `BACKUP_S3_SECRET_KEY` | none | Bucket and credentials of the S3 destination |
| `BACKUP_S3_REGION` | `us-east-1` | Signing region of the S3 destination (`auto` for Cloudflare R2) |
| `BACKUP_S3_PREFIX` | `featherpost/` | Key prefix inside the bucket; a `/` is added at the end if missing |
| `BACKUP_PASSPHRASE` | none | Encrypts backups; at least 12 characters. Keep a copy: without it a backup cannot be restored |

## CLI

```
fpost serve         # run the server (default)
fpost migrate       # apply database migrations and exit
fpost healthcheck   # exit 0 if the local server is healthy (used by Docker)
fpost create-admin --username you [--name "Your name"]
                    # create the administrator, or reset its password and sign out
                    # its sessions; reads the password from stdin
fpost theme check <dir|zip> [--json] [--strict]   # the admin upload's checks; exit 0 pass, 1 refused, 2 usage
```

In Docker: `docker compose exec featherpost fpost create-admin --username you`, then type the password at the `Password:` prompt (it is not shown). From a script, pipe it in instead: `printf '%s\n' "$PASSWORD" | docker compose exec -T featherpost fpost create-admin --username you`.

Before applying migrations to an existing database, Featherpost writes a backup to `$DATA_DIR/backups/`.

`fpost theme check` needs no configuration or database, so it also runs from the image (from v0.2): `docker run --rm -v "$PWD/my-theme:/theme:ro" ghcr.io/featherpost/featherpost:0.2 theme check /theme`.

## Theme kit

Making a theme? The theme kit, `fpost-theme`, starts one from a commented starter theme, previews it with sample posts while you edit, runs the admin's own checks and packs the zip to upload. It is a separate binary, installed from a checkout (prebuilt binaries come in v0.3):

```
cargo install --locked --path crates/fp-theme-kit
fpost-theme new <dir> [--name N]      # a new theme folder from the starter theme
fpost-theme dev <dir> [--bind A]      # preview with sample data at http://127.0.0.1:4000/
fpost-theme check <dir|zip> [--json] [--strict]
fpost-theme pack <dir> [--out P] [--force]   # <name>-<version>.zip that the admin accepts
```

The workflow, the preview's pages and the common errors: [theme authoring guide](docs/theme-authoring.md). The theme contract: [docs/themes.md](docs/themes.md).

## Repository layout

A Cargo workspace: the server is the root package (`src/`, `tests/`, `migrations/`, `templates/`, `assets/`, `themes/default/`, and the admin JavaScript in `web/`), and `crates/` holds the theme library `fp-theme` and the theme kit `fp-theme-kit` (with the starter theme). Engineering docs are in [docs/](docs/README.md).

## Roadmap

- **v0.1**: setup wizard, sign-in, rich-text posts, public blog with the default theme, all three deployment modes, admin in English and Vietnamese
- **v0.2**: theme upload and preview, static HTML posts, Markdown/HTML import (file, folder or zip, with a report and its images), theme starter kit
- **v0.3**: images and fonts, storage alerts, backups (Litestream), export/import
- **v0.4**: Google sign-in, multiple authors and roles, importers (WordPress, Ghost, Hugo), community theme store

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: see [SECURITY.md](SECURITY.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Featherpost by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
