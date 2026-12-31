<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo-light.svg" alt="Featherpost logo: a pen nib with the letter f cut out" width="96" height="96">
  </picture>
</p>

<h1 align="center">Featherpost</h1>

**A lightweight, self-hosted blog engine.** One container, SQLite, an admin panel, switchable themes, and first-class static HTML posts.

[Tiếng Việt](README.vi.md)

> ⚠️ **Status: v0.4.0-rc.13 (alpha).** A release candidate for v0.4; there is no separate v0.3.0 release, its work ships in v0.4. On top of v0.1 (editor, admin dashboard, public blog with a default theme in English and Vietnamese, tags, search, RSS, sitemap, scheduled publishing and previews, Docker packaging in three deployment modes) it has uploadable themes, a theme store and a theme kit, static HTML posts, Markdown and HTML import, an images library with WebP sizes and cover images, blog fonts, a storage monitor with cleanup tools and email or Telegram alerts, off-site backups to Google Drive or S3, and a full-copy download that `fpost restore --file` brings back on another server. It also adds several accounts with three roles (administrator, editor, author), invite links bound to an email and accepted with that Google account, and Google sign-in; an About page, a portfolio page with a downloadable PDF, at `/portfolio` or on a domain of its own, an audit log, page views counted by the server, and a reset to defaults that keeps posts and images. It is alpha software: do not use it for important sites yet.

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
docker run --rm -p 3000:3000 -v featherpost-data:/data ghcr.io/featherpost/featherpost:0.4.0-rc.13
# open http://localhost:3000 and http://localhost:3000/admin
```

Until v0.4.0 is out, only release candidates are published, each under its full tag; the tags `0.4` and `latest` come with the final release.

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

### More people

An administrator invites people from **Members** (Thành viên) in the admin: an email address and a role give a one-time link, valid 48 hours. The link works only for a Google account with that verified address: the person opens it, continues with Google, then picks a display name, a username and a password (the password is for when Google is not available). Anyone else who opens the link gets nothing. Inviting needs the Google client described in [Google sign-in and Drive](#google-sign-in-and-drive). Three roles:

| Role | Can |
|------|-----|
| Administrator | everything, including the blog's look, storage, backups, Members and Settings |
| Editor | edit, publish and delete anybody's posts (also from the trash), upload HTML posts, manage images |
| Author | write, publish and trash their own posts, import Markdown, upload images and delete their own |

The same screen changes a role, makes a password reset link (valid 1 hour), signs someone out of every device, or locks an account (accounts are locked, never deleted, so posts keep their author). The last administrator can never be demoted or locked. Every change in the admin, every sign-in and the `fpost` account commands are recorded in the audit log: administrators read it under Audit log in the menu, filtered by kind (failures only, sign-ins, posts, …) and by person. Everyone can link one Google account in Settings › Account and sign in with it from the sign-in page; Google sign-in never creates an account by itself, and an administrator can unlink someone's Google account (the person keeps their password).

### About page

In **Blog › About**, an administrator makes one page about the blog's author at `/about`. Upload a Markdown file, an HTML page, a folder or a `.zip`, or write it in the editor; a later upload replaces the content, and an HTML page keeps its own design. The page starts as a draft. Once published it is in the blog's menu, and never in lists, search, tags or the feed.

An uploaded theme shows the page too, but the menu item only when it uses `nav.about` ([themes](docs/themes.md#5-context-variables)).

### Portfolio

**Portfolio**, in the admin's menu, holds one page, at `/portfolio` on the blog or on a domain of its own such as `me.example.com`: a CV, a profile, a collection of work. Upload an HTML file, a folder or a `.zip`, as for an HTML post. The page fills the whole window and keeps its own design, outside the blog's theme; to change the look or the words, upload another file. It starts as a draft, and never appears in lists, search, tags or the feed. Only administrators see it in the admin.

- **Its address.** With `DEPLOY_MODE=single` or `local` it is `/portfolio` on the blog, and there is nothing to set up. With `split` it needs a domain of its own, like the other parts: without one you can upload and preview it, not publish it. `single` can have the domain too; `/portfolio` then leads there. Set `PORTFOLIO_HOST` in `.env`, or run `fpostctl config portfolio me.example.com`, and point the domain's DNS record at the server. The bundled Caddy gets the certificate by itself; behind another reverse proxy, add the domain to it yourself ([operations](docs/operations.md#a-domain-for-the-portfolio)). Settings › System in the admin shows the address and does not change it.
- **PDF.** Add a PDF (at most 10 MB) and a thin bar above the page has a button that downloads it, with your own text ("Download CV (PDF)" if you leave it empty). When the page changes after the PDF was uploaded, the admin reminds you to check the PDF.
- **Links with the blog.** Two switches: a link from the page to the blog, and the page's item in the blog's menu. An uploaded theme shows the item once it uses `nav.portfolio`.

## Deploying on a server

On a Linux server (x86_64 or aarch64), one command, run in a terminal on the server (after signing in with `ssh`, for example):

```bash
curl -fsSL https://github.com/featherpost/fpostctl/raw/main/install.sh | sudo sh
```

Before you run it, you need:

- a server with a public address, with ports 80 and 443 open;
- a domain with an A record pointing to the server; for three domains (Custom), one record for each. If a record is not there yet, `init` shows what to create and waits for it.

The command installs [`fpostctl`](#deploy-with-fpostctl) and starts `fpostctl init`, which asks for your language (Vietnamese or English), offers to install Docker when it is missing, and then asks how to set the blog up:

- **Quick:** one domain (`single` mode), with automatic HTTPS from the bundled Caddy. It asks only for the domain and your email.
- **Custom:** three domains (`split` mode) or one, your own reverse proxy, a Docker network and the other settings.

It ends with the one-time link that creates the administrator.

### Deployment modes

Featherpost supports three deployment modes (`DEPLOY_MODE`):

| Mode | Hosts | Isolation | Use when |
|------|-------|-----------|----------|
| `split` | `blog.`, `admin.`, `pages.` | full: three separate origins | you control DNS for a domain |
| `single` | one host (`/admin`, `/p/`) | HTML posts sandboxed with CSP; the admin shares the blog's address | you only have one hostname |
| `local` | any (HTTP) | HTML posts sandboxed with CSP as in `single`; no TLS, for testing only | localhost or LAN |

`single` is the simplest, and what Quick sets up; `split` is safer. You can start with one domain and move to three later with `fpostctl change-host`.

In `single` mode that sandbox is all that keeps HTML posts apart from the admin. `split` gives each of the blog, the admin and the HTML posts its own address, which is safer. Uploaded themes cannot contain JavaScript in any mode.

### Set up by hand

Without the one-line command, with Docker and the Compose plugin already installed:

```bash
mkdir featherpost && cd featherpost
# copy deploy/docker-compose.yml, deploy/Caddyfile.split (or .single) and deploy/.env.example here
cp .env.example .env && $EDITOR .env        # set DEPLOY_MODE, hosts, SESSION_SECRET, ACME_EMAIL, DATA_PATH
                                            # and FEATHERPOST_VERSION=0.4.0-rc.13 (0.4 exists only once v0.4.0 is out)
                                            # single mode: also CADDYFILE=./Caddyfile.single
sudo mkdir -p /srv/featherpost/data && sudo chown -R 65532:65532 /srv/featherpost/data
docker compose up -d
docker compose logs featherpost | grep setup   # the one-time /admin/setup?token=… link
```

Caddy obtains HTTPS certificates automatically. Already running Nginx, Traefik or a Cloudflare Tunnel? Use `deploy/docker-compose.no-proxy.yml`, and read the proxy settings at its top (forwarded headers, and bodies up to 110 MB: Nginx accepts 1 MB by default).

A reverse proxy on another server? Add the app's private address under `ports` in `docker-compose.no-proxy.yml` (its comments say how, and how to keep the port closed to everyone but the proxy), or with `fpostctl`, answer `init`'s question or run `fpostctl config publish 10.0.0.5:3000`. Then set `TRUSTED_PROXIES` to the proxy's address: otherwise any host on that private network can reach the app and set the client address that sign-in rate limiting uses. Firewall the port to the proxy alone, and encrypt the hop (WireGuard, for example) unless the private network is yours alone: passwords and session cookies cross it in plain HTTP.

### Deploy with fpostctl

`fpostctl` does the steps above for you, and looks after the server later: updates with a snapshot and an automatic rollback, and changes of address. The one-line command installs it; you can also download it from the [fpostctl releases](https://github.com/featherpost/fpostctl/releases) and run `fpostctl init` yourself. The one-line command sets the blog up as root, in `/srv/featherpost`, so run these on the server with `sudo`:

```bash
sudo fpostctl status
sudo fpostctl update                # snapshot, pull, restart, wait for health; rolls back by itself on failure
sudo fpostctl change-host           # other domain names, or one domain instead of three and back
ssh -t me@blog.example.com sudo fpostctl status   # from your own machine
```

On Fedora and related systems `sudo` may not find `/usr/local/bin`: use `sudo /usr/local/bin/fpostctl` then. `fpostctl --host <user@server>` also runs commands from your own machine (with `fpostctl` installed on both), but without `sudo` on the server: with this setup it needs an SSH login as root, which many cloud servers do not allow.

With the bundled Caddy, `change-host` redirects the old links to the new addresses (302, so keep the old DNS records); with your own reverse proxy it lists the redirects for you to add. It puts everything back when the blog does not answer. Two limits: going from three domains to one with the old HTML-pages name as the main name breaks the old page links of that name, and swapping two names and then swapping them back loses the redirects of the first change. If your `fpostctl` has no `change-host`, run `sudo fpostctl upgrade` first.

`init` needs a terminal; if it stops half way, run `sudo fpostctl init` again and it resumes. The blog is down only while the database is copied for a snapshot. See the [fpostctl README](https://github.com/featherpost/fpostctl#readme) for every command.

## Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `DEPLOY_MODE` | `local` | `split`, `single` or `local` |
| `PUBLIC_HOST` / `ADMIN_HOST` / `PAGES_HOST` | none | Hostnames (required in `split`; `PUBLIC_HOST` required in `single`) |
| `PORTFOLIO_HOST` | none | The portfolio's own domain, different from the others (`split` and `single`; ignored in `local`). Without it `split` cannot publish the portfolio, and `single` has it at `/portfolio` |
| `DATA_DIR` | `./data` (`/data` in Docker) | Database, media, pages, themes, backups |
| `DATABASE_PATH` | `$DATA_DIR/featherpost.db` | SQLite database file |
| `BIND_ADDR` | `0.0.0.0:3000` | Listen address |
| `WORKER_THREADS` | `2` | Async worker threads |
| `TRUSTED_PROXIES` | none | The reverse proxy's address or range (`10.0.0.2`, `10.0.0.0/24`, several separated by commas), as the app sees it. Only these peers (and loopback) may set the client address with `X-Forwarded-For`, which sign-in rate limiting uses. Unset: any private address may, which suits the bundled Caddy and a proxy on the same server; set it when the proxy is on another server |
| `THEME_STORE` | `on` | `off` removes the theme store from Blog › Theme, and with it every request to the store (GitHub Pages) |
| `METRICS_ADDR` | none | Serve `/metrics` (Prometheus text) on this address only, for example `127.0.0.1:9100`; off when unset. Never on the blog's hosts and without a session, so keep it off the internet |
| `HEARTBEAT_URL` | none | Ping URL of an outside check such as Healthchecks.io: the server says it is alive every few minutes, and the check alerts you when the pings stop. See [operations](docs/operations.md#1-watching-the-blog) |
| `HEARTBEAT_INTERVAL_MINUTES` | `5` | Minutes between pings (1 to 60) |
| `MEDIA_DECODE_BUDGET_MIB` | `180` | Memory (MiB, 64 to 4096) the pixels of one image may take while its smaller sizes are made. The default fits a 256 MiB container; use about 300 for 512 MiB. Pictures over 40 MP get no smaller sizes whatever the value |
| `LOG_FORMAT` | text (`json` in Docker) | `json` for structured logs |
| `RUST_LOG` | `info,tower_http=info,sqlx=warn` | Log filter; add `tower_http=debug` for one line per request. Each request's log lines carry the id it answers with in `X-Request-Id` |
| `SESSION_SECRET` / `SESSION_SECRET_FILE` | none | Signing key of at least 32 bytes, required in `split` and `single` (`openssl rand -hex 32`) |
| `SMTP_URL` | none | Mail server for alert emails: `smtps://user:pass@host:465` (TLS) or `smtp://user:pass@host:587` (STARTTLS, required). Percent-encode special characters in the user and password. An invalid value stops startup |
| `SMTP_FROM` | none | Sender of alert emails, `alerts@example.com` or `Blog <alerts@example.com>`; email alerts need both `SMTP_URL` and `SMTP_FROM` |
| `TELEGRAM_BOT_TOKEN` | none | Bot token for Telegram alerts (from @BotFather) |
| `GOOGLE_CLIENT_ID` / `GOOGLE_CLIENT_SECRET` | none | Your Google OAuth client, used for Google sign-in and invites and for the Google Drive backup destination; set both or neither (see [Google sign-in and Drive](#google-sign-in-and-drive)) |
| `BACKUP_S3_ENDPOINT` | none | S3-compatible backup endpoint, `https://...` (plain `http://` only to localhost, 127.0.0.1 or [::1]). The S3 destination needs `BACKUP_S3_ENDPOINT`, `BACKUP_S3_BUCKET`, `BACKUP_S3_ACCESS_KEY` and `BACKUP_S3_SECRET_KEY`; with some but not all of them set, startup stops and names the missing ones |
| `BACKUP_S3_BUCKET` / `BACKUP_S3_ACCESS_KEY` / `BACKUP_S3_SECRET_KEY` | none | Bucket and credentials of the S3 destination |
| `BACKUP_S3_REGION` | `us-east-1` | Signing region of the S3 destination (`auto` for Cloudflare R2) |
| `BACKUP_S3_PREFIX` | `featherpost/` | Key prefix inside the bucket; a `/` is added at the end if missing |
| `BACKUP_PASSPHRASE` | none | Encrypts backups; at least 12 characters. Keep a copy: without it a backup cannot be restored |

Each secret (`SESSION_SECRET`, `SMTP_URL`, `TELEGRAM_BOT_TOKEN`, `GOOGLE_CLIENT_SECRET`, `BACKUP_S3_SECRET_KEY`, `BACKUP_PASSPHRASE`, `HEARTBEAT_URL`) can instead be read from a file: set `<NAME>_FILE` to its path, as Docker secrets give them. The file wins when both are set; only the line ending at its end is removed, and an unreadable file stops startup. Keep `.env` private (`chmod 600 .env`), and put a value containing `$` in single quotes (`BACKUP_PASSPHRASE='a$b c'`): Docker Compose reads `$` as a variable.

## CLI

```
fpost serve         # run the server (default)
fpost migrate       # apply database migrations and exit
fpost healthcheck   # exit 0 if the local server is healthy (used by Docker)
fpost create-admin --username you [--name "Your name"]
                    # create the first account (an administrator), or reset the password
                    # of an existing account and sign out its sessions (its role and lock
                    # stay; the command says so); reads the password from stdin. More people
                    # join through invite links (Members)
fpost theme check <dir|zip> [--json] [--strict]   # the admin upload's checks; exit 0 pass, 1 refused, 2 usage
fpost restore [--list] [--snapshot STAMP] [--check] [--force] [--from drive|s3] [--file PATH]
                    # restore the blog from a backup or a downloaded copy (see Backups); exit 0 done, 1 refused or failed, 2 usage
```

In Docker: `docker compose exec featherpost fpost create-admin --username you`, then type the password at the `Password:` prompt (it is not shown). From a script, pipe it in instead: `printf '%s\n' "$PASSWORD" | docker compose exec -T featherpost fpost create-admin --username you`.

Before applying migrations to an existing database, Featherpost writes a backup to `$DATA_DIR/backups/`.

`fpost theme check` needs no configuration or database, so it also runs from the image (from v0.2): `docker run --rm -v "$PWD/my-theme:/theme:ro" ghcr.io/featherpost/featherpost:0.4.0-rc.13 theme check /theme`.

## Google sign-in and Drive

**Google OAuth client.** Google sign-in (and with it, inviting people) and the Google Drive destination use the same client, which you create yourself in about five minutes at no cost. One client serves both; you only need the Drive API enabled if you use Drive:

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project and, if you will back up to Drive, enable the **Google Drive API** for it.
2. Configure the OAuth consent screen (user type External) with the account that owns the Drive (sign-in asks only for `openid email profile`).
3. **Publish the app: set its status to "In production".** While it stays in "Testing", Google revokes Drive access after 7 days and backups start failing (the admin shows an alert), and only listed test users can sign in.
4. Create credentials: OAuth client ID, type **Web application**. Add the authorized redirect URIs `https://<your ADMIN_HOST>/admin/auth/google/callback` (sign-in and invites), `https://<your ADMIN_HOST>/admin/settings/backup/drive/callback` (Drive) and `http://localhost` (used by `fpost restore` on a new machine). In `single` mode `<your ADMIN_HOST>` is the one public host.
5. Put the client ID and secret in `.env` as `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET`, restart, and connect Drive in Settings › Backup if you use it. In `DEPLOY_MODE=local` Google sign-in and connecting Drive work only when the admin is opened on a loopback host (`localhost`, `127.0.0.1` or `[::1]`; Google itself accepts plain `http` redirects only to `localhost` and `127.0.0.1`); otherwise it needs an `https` `ADMIN_HOST`.

The Drive refresh token is stored in `DATA_DIR/secrets/drive.json` (readable only by the app), not in the database.

## Backups

Featherpost backs itself up to Google Drive or to any S3-compatible bucket (Cloudflare R2, Backblaze B2, Oracle Object Storage, AWS S3, MinIO). It does not keep copies on the same disk, which would not survive the failures a backup is for, and it needs no other program. Set it up in the admin under Settings › Backup.

**What is backed up.** A consistent copy of the database and the files in `media/`, `pages/` (HTML posts and the portfolio's PDF) and `themes/` of `DATA_DIR`. Sessions and the email and Telegram delivery records are removed from the database copy, so everyone is signed out after a restore. `tmp/`, `backups/` (the pre-migration copies) and `secrets/` (the Google token) are never included. Each run sends only files that are new or changed, so a quiet blog costs almost nothing; a scheduled run with no change since the last good one is skipped.

**Choose a destination.** One is active at a time, chosen in Settings › Backup. Each shows only when it is set up:

- **Google Drive.** Set `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` ([Google sign-in and Drive](#google-sign-in-and-drive)), then click "Connect Google Drive" in Settings › Backup. Featherpost asks only for the `drive.file` permission, so it sees just the files it created, in a folder named "Featherpost backup".
- **S3-compatible storage.** Set `BACKUP_S3_ENDPOINT`, `BACKUP_S3_BUCKET`, `BACKUP_S3_ACCESS_KEY` and `BACKUP_S3_SECRET_KEY`; `BACKUP_S3_REGION` (default `us-east-1`; Cloudflare R2 accepts `auto`) and `BACKUP_S3_PREFIX` (default `featherpost/`) are optional. Use a private bucket, with credentials that can only write to that prefix if your provider allows it.

All the variables are in the [configuration table](#configuration); they are read at startup, so restart after changing them (`docker compose up -d`).

**Encryption.** Set `BACKUP_PASSPHRASE` (at least 12 characters; startup fails with a shorter one) and every backup is encrypted in the standard [age](https://age-encryption.org) format, so the `age` tool can open the files even without Featherpost. Without it backups are stored in plain form and Settings shows a warning. **Keep a copy of the passphrase somewhere other than this server: if it is lost, the encrypted backups cannot be opened.** Changing it (or switching encryption on or off) starts a new chain: the next run sends every file again, and the older backups still need the old passphrase until they age out.

**Schedule and retention.** Settings › Backup sets how often to back up (every 1, 6, 12 or 24 hours; default 6), the start time in the blog's time zone (default 03:00) and how many backups to keep (7, 14, 30, 60 or 90; default 14). "Back up now" in Settings › Backup or on the Storage page runs one at once. Old backups are deleted only after a new one has succeeded. History for the last 90 days is under Storage › Backup history. A failed backup, a failed restore check and more than 24 hours without a good backup are shown in the admin and sent by email and Telegram if you set those up (Settings › Alerts).

**Weekly restore check.** Once a week Featherpost downloads the newest backup's database, decrypts it, runs SQLite's `integrity_check` and confirms every file pack the backup needs is still at the destination. A failed check raises an alert (a check the network cut off is simply tried again after the next backup); you do not need to remember to test your backups.

**Restore on a new machine.** Install Featherpost as usual with the same `.env` (the backup variables and, if used, `BACKUP_PASSPHRASE`), an empty data folder, and do not start the blog yet. Then:

```bash
docker compose run --rm -it featherpost restore --list      # see the backups
docker compose run --rm -it featherpost restore --check      # optional: verify without restoring
docker compose run --rm -it featherpost restore             # restore the newest backup
docker compose up -d
```

Without Docker, run `fpost restore` with the same environment. Details:

- `--list` prints each backup's stamp, time, size and whether it is encrypted. `--snapshot STAMP` restores that one instead of the newest. `--check` downloads and verifies a backup (every pack's SHA-256 and the database) and writes nothing except its own temporary folder under `DATA_DIR/tmp`, removed afterwards (packs are hashed as they download and never stored). `--from drive` or `--from s3` chooses the source when both are set up (otherwise S3 if its variables are set, else Google Drive).
- On a new machine Google Drive is not connected yet: the command prints an address. Open it in any browser, approve, and the browser ends on a page that does not load; copy that page's address from the address bar and paste it into the terminal. The `http://localhost` redirect URI from the client setup must be allowed.
- If the backup is encrypted and `BACKUP_PASSPHRASE` is not set, the command asks for the passphrase (not shown as you type). Set the variable to the same passphrase before starting the blog, or the next backup starts a new, unencrypted chain.
- `--file PATH` restores from a downloaded copy (below) instead of a destination. It cannot be combined with `--from`, `--list` or `--snapshot`; `--check` and `--force` work as usual. Afterwards the backup chain is forgotten, so the next backup is a full one.
- It refuses to run when the data folder already holds a blog. With `--force` it first moves the database and the `media/`, `pages/` and `themes/` folders to `DATA_DIR/pre-restore-<stamp>/`; nothing is deleted.
- **Stop the server first** (`docker compose stop featherpost`). Restore and server lock `DATA_DIR/restore.lock` against each other, so `fpost serve` will not start during a restore and `fpost restore` will not run beside a server.
- Everything is downloaded and checked before anything is put in place, and the database is written last; if a download or a check fails, the data folder is as it was. Restored files keep their modification times, so the next backup continues the same chain instead of sending everything again.
- Afterwards it prints how many posts and files came back. Start the blog with `fpost serve` (or `docker compose up -d`) and sign in; sessions are not part of a backup.

## Download a full copy

To keep a copy yourself, or to move the blog without a Google Drive or S3 destination, open Storage (Lưu trữ in Vietnamese) in the admin and click "Download export (.zip)" ("Tải bản export (.zip)" in Vietnamese) on the Backup card. That is the only way into the page; there is no link in Settings. The page asks for your current password, then streams `featherpost-<stamp>.zip`: the same content as a backup (see "What is backed up"), written as one zip that `fpost restore --file` reads.

- The file is encrypted only when `BACKUP_PASSPHRASE` is set. Otherwise it holds everything, password hashes and alert emails included, so store it like a password.
- A download is not a backup: it does not change the backup chain, and the Storage history lists it as an export. Each download is written to the audit log as `backup.export`.
- While a download runs, scheduled backups wait. A download the browser stops reading for 5 minutes is cancelled, and a failed one ends as a failed download, never as a file that looks complete.

## Move the blog to another server

1. On the old server, download a full copy (above) and keep the `.zip`.
2. On the new server, install Featherpost with the same `.env` (and `BACKUP_PASSPHRASE` if the copy is encrypted), an empty data folder, and do not start the blog. Put the file in the data folder (in Docker, the host folder `DATA_PATH`, default `/srv/featherpost/data`, which the container sees as `/data`).
3. Restore from it, then start:

```bash
docker compose run --rm -it featherpost restore --file /data/featherpost-<stamp>.zip
docker compose up -d
```

Without Docker: `fpost restore --file ./featherpost-<stamp>.zip`. Add `--check` first to verify the file without restoring. Sessions are not part of a copy, so everyone signs in again. The backup chain is forgotten, so the first backup from the new server sends every file once. The container runs as uid 65532, so the file must be readable by it (`sudo chown 65532:65532 /srv/featherpost/data/featherpost-<stamp>.zip`); delete it from the data folder once the blog is back, since an unencrypted copy holds password hashes.

## Upgrade and roll back

For a full disk, a damaged database, alerts that stopped, a host or secret change and monitoring, see [operations](docs/operations.md).

Pin a version in `.env` (`FEATHERPOST_VERSION=0.4`, as in `.env.example`) rather than `latest`, so the blog only changes when you decide. Until v0.4.0 is out, use the full tag of a release candidate (`0.4.0-rc.13`). `0.4` follows the bug-fix releases `0.4.x`; a new minor version (`0.5`) can change the database.

**Upgrade.**

1. Read the [changelog](CHANGELOG.md) for the versions in between, and note the version you run now (`curl -s https://<admin host>/healthz` shows it).
2. Set the new `FEATHERPOST_VERSION` in `.env`, then:

```bash
docker compose pull featherpost
docker compose up -d
docker compose logs -f featherpost     # wait for "listening"; Ctrl-C to stop following
```

When the new version changes the database, it first saves a copy of the old one as `backups/pre-migrate-<from>-to-<to>-<time>.db` in the data folder (once per upgrade, even when a failing upgrade restarts again and again; the three newest copies are kept, and the upgrade stops if the disk has no room for the copy). An older image cannot open a database a newer one has changed: it stops with "database migration failed". To go back, use that copy.

**Roll back** (changes made since the upgrade are lost; files added since stay on disk and are harmless):

```bash
docker compose stop featherpost
cd /srv/featherpost/data                          # your DATA_PATH
ls backups/pre-migrate-*                          # the newest is the one the upgrade made
sudo mkdir failed-upgrade && sudo mv featherpost.db featherpost.db-wal featherpost.db-shm failed-upgrade/ 2>/dev/null
sudo cp backups/pre-migrate-<from>-to-<to>-<time>.db featherpost.db
sudo chown 65532:65532 featherpost.db
# set FEATHERPOST_VERSION back to the version you noted, then:
docker compose up -d
```

If the pre-migrate copy is missing or damaged, restore the last backup made before the upgrade with the old version (`restore --list`, then `restore --snapshot <stamp> --force`; see [Backups](#backups)). A backup made by a newer version is refused by an older one. Delete old `pre-migrate-*` copies once the new version has run well for a while: each is a full copy of the database.

## Theme kit

Making a theme? The theme kit, `fpost-theme`, starts one from a commented starter theme, previews it with sample posts while you edit, runs the admin's own checks and packs the zip to upload. It is a separate binary, installed from a checkout (prebuilt binaries are planned):

```
cargo install --locked --path crates/fp-theme-kit
fpost-theme new <dir> [--name N]      # a new theme folder from the starter theme
fpost-theme dev <dir> [--bind A] [--lang en|vi]   # preview with sample data at http://127.0.0.1:4000/
fpost-theme check <dir|zip> [--json] [--strict]
fpost-theme pack <dir> [--out P] [--force]   # <name>-<version>.zip that the admin accepts
```

To start from a theme you already have, download it from Blog › Theme ("Download .zip"; the built-in theme comes renamed `default-copy`), unzip it and work on that folder.

The workflow, the preview's pages and the common errors: [theme authoring guide](docs/theme-authoring.md). The theme contract: [docs/themes.md](docs/themes.md).

## Repository layout

A Cargo workspace: the server is the root package (`src/`, `tests/`, `migrations/`, `templates/`, `assets/`, `themes/default/`, and the admin JavaScript in `web/`), and `crates/` holds the theme library `fp-theme` and the theme kit `fp-theme-kit` (with the starter theme). Engineering docs are in [docs/](docs/README.md).

## Roadmap

- **v0.1**: setup wizard, sign-in, rich-text posts, public blog with the default theme, all three deployment modes, admin in English and Vietnamese
- **v0.2**: theme upload and preview, static HTML posts, Markdown/HTML import (file, folder or zip, with a report and its images), theme starter kit
- **v0.4** (the v0.3 work ships here; there is no separate v0.3.0 release): images and fonts, storage alerts, backups (Google Drive, S3), full-copy download and `fpost restore --file` (restoring from the admin comes later), several accounts with three roles and invite links, Google sign-in, an About page, a portfolio page with a downloadable PDF, at `/portfolio` or on a domain of its own, theme download as a zip, an audit log page for administrators, and page views (counted by the server, shown per day for the blog and each post)
- **Later**: importers (WordPress, Ghost, Hugo), community themes in the theme store, and password invites confirmed by an emailed code

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: see [SECURITY.md](SECURITY.md).

## License

Featherpost is licensed under the [GNU Affero General Public License, version 3](LICENSE) (`AGPL-3.0-only`). You may run it, change it and host it for others, also for money; if you run a changed version for others over a network, you must offer them its source under the same licence. The admin links the source of the running version (sign-in page, Settings › System); a fork points `repository` in `Cargo.toml` at its own source.

This covers the whole repository: the server, the theme core (`crates/fp-theme`), the theme kit (`crates/fp-theme-kit`), the built-in theme and the kit's starter theme. A theme made from the built-in or the starter theme is a changed version of them and stays under the AGPL; a theme written from scratch may use any licence.

Versions up to v0.4.0-rc.5 were released under MIT OR Apache-2.0 and stay so.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Featherpost by you is licensed under `AGPL-3.0-only`, without any additional terms or conditions.
