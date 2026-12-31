# Operations runbooks

What to do when something goes wrong on a running blog, and routine changes
that touch secrets or hosts. Commands assume the Docker Compose setup of the
README (data folder `/srv/featherpost/data`, the `DATA_PATH` of `.env`, seen
as `/data` in the container). Upgrade and roll back:
[README](../README.md#upgrade-and-roll-back). Moving to a new server:
[README](../README.md#move-the-blog-to-another-server).

## 1. Watching the blog

`/healthz` answers `200` while the database answers and the data disk takes a
write, `503` with a `reason` (`database` or `disk`) otherwise. Docker's own
health check calls it every 30 s (`docker ps` shows `unhealthy`), but Docker
does not restart an unhealthy container and nobody is told. Watch it from
outside as well:

- **An uptime monitor** (any external HTTP check) on
  `https://<public host>/healthz` and on the home page, every few minutes.
  It also catches what the app cannot see: DNS, certificates, the proxy, the
  machine itself.
- **A heartbeat** ("dead man's switch", optional): set `HEARTBEAT_URL` to
  the ping URL of a check at Healthchecks.io (or a monitor that takes the
  same `<url>` and `<url>/fail` pings). The server pings it every
  `HEARTBEAT_INTERVAL_MINUTES` (default 5) while the database answers and
  the disk takes a write, and pings `<url>/fail` with the reason when they
  do not. When the pings stop (the machine, the container or the app is
  down), the check alerts you. Give the check a period equal to the
  interval and a grace time of about twice the interval, so a restart or
  an upgrade does not alert. Unlike the uptime monitor it needs nothing to
  reach the blog from outside, but it cannot see DNS, certificate or
  proxy failures: use both when the blog is public. A ping that does not
  get through is logged once as a warning (`heartbeat: the monitor cannot
  be reached`) and again when it gets through.
- **Metrics** (optional): set `METRICS_ADDR=127.0.0.1:9100` (or an address on
  a private network) and scrape `/metrics` with Prometheus or a compatible
  agent. Useful alerts: `featherpost_http_responses_total{class="5xx"}`
  rising; `featherpost_disk_free_bytes` under 10 % of
  `featherpost_disk_total_bytes`; `time() -
  featherpost_last_backup_success_timestamp_seconds` over twice the backup
  interval; `featherpost_notification_deliveries_pending` staying above 0
  for an hour.
- **The admin's notices** (the bell): disk levels, failed backups, a failed
  database check, a theme that fails on a page, alerts that could not be sent.
  Settings › Alerts sends the important ones by email or Telegram.

Logs: `docker compose logs --since 1h featherpost`. Every answer carries an
`X-Request-Id`; the log lines of that request carry the same `id`, so an
error a visitor reports with the id can be found with
`docker compose logs featherpost | grep <id>`.

## 2. The disk is full

Symptoms: uploads are refused with a "disk almost full" message (the
editor's image upload answers `507`, `disk_full`), the dashboard shows the
disk level in red, `/healthz` answers `503` with `"reason":"disk"`, backups fail.

1. See what takes the room: Storage (Lưu trữ) in the admin shows the parts
   (images, HTML posts, trash, revisions, database, other). On the server:

   ```bash
   sudo du -sh /srv/featherpost/data/* | sort -h
   df -h /srv/featherpost/data
   ```

2. Safe to delete while the blog runs:
   - `backups/pre-migrate-*.db`, once the version that made them has run well
     (each is a full copy of the database);
   - `pre-restore-*/` folders left by a `restore --force`, once the restored
     blog is checked (they hold the old blog);
   - a `featherpost-*.zip` copy you downloaded or restored from;
   - Docker's own leftovers: `docker image prune` (old images), and the
     container logs if their rotation was changed.
3. Free room from inside the admin (Storage › cleanup tools): empty the
   trash, remove old revisions, delete unused images, orphan files, then
   compact the database (`VACUUM`, which needs free space of at least the
   size of the database, so run it last; the tool refuses a database over
   1 GB).
4. **Never** delete `featherpost.db`, `featherpost.db-wal`,
   `featherpost.db-shm`, `media/`, `pages/` (HTML posts, and the About
   page's PDF in `pages/cv/`), `themes/` or `secrets/` by hand. `tmp/` holds
   only work in progress: stop the blog before clearing it.
5. If the disk is still too small, grow it (or move `DATA_PATH` to a larger
   one: stop the blog, copy the whole folder keeping owners, point
   `DATA_PATH` at it, start).

## 3. The database is damaged

Symptoms: a critical notice "database check failed" (`db.integrity_failed`,
from the weekly `PRAGMA integrity_check`), errors such as "database disk image
is malformed" in the logs, `/healthz` answering `503` with
`"reason":"database"`.

1. Stop writing to it: `docker compose stop featherpost`.
2. Keep the damaged files for later: copy `featherpost.db*` to another folder.
3. Check whether the last backup is good before trusting it:

   ```bash
   docker compose run --rm -it featherpost restore --list
   docker compose run --rm -it featherpost restore --snapshot <stamp> --check
   ```

   Backups keep the newest 14 snapshots by default (Settings › Backup): pick
   the newest one made before the first sign of damage.
4. Restore it (the damaged data is moved to `pre-restore-<stamp>/`, never
   deleted):

   ```bash
   docker compose run --rm -it featherpost restore --snapshot <stamp> --force
   docker compose up -d
   ```

5. With no backup, try SQLite's own recovery on the copy from step 2 with the
   `sqlite3` tool (`sqlite3 broken.db ".recover" | sqlite3 recovered.db`),
   check it with `PRAGMA integrity_check`, and put it in place as
   `featherpost.db` (owner `65532:65532`) with the blog stopped.

Changes made after the restored snapshot are lost. Images and HTML posts
added after it stay in the `pre-restore-*` folder.

## 4. Alerts stopped arriving

1. Settings › Alerts: is the channel on, with a recipient? "Send a test"
   sends one at once and shows the error if it fails.
2. A notice "alerts could not be sent" (`alerts.delivery_failed`) in the bell
   means every retry failed; its text names the channel.
3. Email: `SMTP_URL` and `SMTP_FROM` must both be set; the log names the
   SMTP error (`docker compose logs featherpost | grep -i smtp`). Many
   providers need an app password, and the sender must be one the account may
   use.
4. Telegram: `TELEGRAM_BOT_TOKEN` must be set and the chat ID (or
   `@channel`) in Settings › Alerts right. A bot can only write to a person
   who has started it (send it `/start`), and to a group or channel it is a
   member (for a channel, an administrator) of.
5. With metrics on, `featherpost_notification_deliveries_pending` staying
   above 0 shows messages waiting for a retry.

## 5. Changing a host name

The admin's cookies are tied to its host (`__Host-` cookies), so everyone
signs in again after the admin host changes.

### With fpostctl

```bash
sudo fpostctl change-host                                   # asks
sudo fpostctl change-host --public-host new.example.com     # the others stay as they are
sudo fpostctl change-host --mode split --admin-host admin.example.com --pages-host pages.example.com
```

It renames the hosts, or moves the blog between one domain (`single`) and
three (`split`). Create the DNS records for the new names first. It shows what
changes and what is left for you to do (such as the new redirect URIs of the
Google OAuth client) and asks before it starts; `--dry-run` stops there. With
the bundled Caddy it waits for DNS, redirects the old addresses with `302`
(keep their DNS records) and puts everything back when the blog does not
answer. With your own reverse proxy it lists the redirects to make there. The
[fpostctl README](https://github.com/featherpost/fpostctl#change-the-blogs-address)
has every option.

Two limits:

- From three domains to one, with the old `PAGES_HOST` as the one name, that
  name's old page links stop working.
- Swapping two names and then swapping them back loses the redirects of the
  first change.

### By hand, without fpostctl

To change `PUBLIC_HOST`, `ADMIN_HOST` or `PAGES_HOST`:

1. Create the DNS record for the new name, pointing to the server.
2. If Google sign-in or Drive is used, add the new redirect URIs to the
   Google OAuth client (`https://<new admin host>/admin/auth/google/callback`
   and `https://<new admin host>/admin/settings/backup/drive/callback`) before
   switching; remove the old ones afterwards.
3. Change the name in `.env` and restart both containers:
   `docker compose up -d` (Caddy gets a certificate for the new name on its
   first request).
4. Old links: Caddy can send the old name to the new one. Add a site block to
   the Caddyfile for the old name with
   `redir https://<new host>{uri} 302`, and keep its DNS record. Use `302`,
   not a permanent redirect: browsers remember a permanent one, which gets in
   the way if the name changes back. Then `docker compose restart caddy`:
   without a restart Caddy does not read the new block.
5. Browsers and feed readers follow the redirect; the blog's own links use the
   new name at once.

### A domain for the portfolio

In `single` mode the portfolio is the blog's `/portfolio` and needs nothing
here; a domain of its own is optional, and `/portfolio` then redirects to it.
In `split` mode it is served only on a domain of its own and cannot be
published without one. The domain can be set before or after the page is made:

1. Create the DNS record for the name, pointing to the server that has the
   reverse proxy.
2. `fpostctl config portfolio me.example.com`, or by hand: set
   `PORTFOLIO_HOST=me.example.com` in `.env`, then `docker compose up -d`.
   The admin shows the name in Settings › System.
3. Publish the page in the admin and open the address. The bundled Caddy gets
   the certificate for the name when it starts with it; until the DNS record
   is there it tries again by itself.

The bundled Caddy needs the `Caddyfile.split` or `Caddyfile.single` and the
`docker-compose.yml` of this version or later: they pass `PORTFOLIO_HOST` on
and have a site for it (your own snippets in `caddy.d/` stay).

Behind another reverse proxy, also one on another server, add the name there
yourself, with its certificate, forwarded to the app like `PUBLIC_HOST` and
with the original `Host` header. For Caddy:

```
me.example.com {
	reverse_proxy <address of the app>:3000
}
```

To take the domain away: `fpostctl config portfolio --none`, or remove the
line and run `docker compose up -d`. In `single` mode the page is at
`/portfolio` of the blog again. In `split` mode the page, its PDF and its menu
item are gone for readers at once. Nothing stored changes, and a page that was
published is back when a domain is set again.

If the page does not open: on the server,
`curl -i -H 'Host: me.example.com' http://127.0.0.1:3000/` must answer `200`.
`421` means the app does not have the name (check `.env`, then
`docker compose up -d`); `404` means the page is not published. With `200`,
look at the DNS record and the proxy's log (`docker compose logs caddy`).

## 6. Changing a secret

| Secret | What a change does | How |
|--------|--------------------|-----|
| `SESSION_SECRET` | Signs preview links and the short-lived Google sign-in, invite and Drive-connect states: open previews and a sign-in in progress stop working. Sessions are not signed by it and stay valid. | Set the new value (`openssl rand -hex 32`), `docker compose up -d`. To also end every session, use "Sign out all other devices" in Settings › Account (or per member). |
| `BACKUP_PASSPHRASE` | The next backup starts a new chain encrypted with the new phrase (every file sent once more). Older backups still need the old phrase: keep it until they have aged out of retention. | Set the new value, restart, "Back up now", check the run succeeded. |
| `BACKUP_S3_ACCESS_KEY` / `BACKUP_S3_SECRET_KEY` | None for the data; the next run uses the new key. | Create the new key with the provider, set it, restart, "Back up now", then revoke the old key. |
| `GOOGLE_CLIENT_SECRET` | Google sign-in and the Drive connection use the new secret; the Drive refresh token stays valid. | Add a new secret in the Google console, set it, restart, check sign-in and a backup, then delete the old secret. |
| `SMTP_URL` password, `TELEGRAM_BOT_TOKEN` | Only the next messages. | Set it, restart, Settings › Alerts › "Send a test". |

Keep `.env` readable only by its owner (`chmod 600 .env`), or move secrets to
files with the `<NAME>_FILE` variables.

## 7. With fpostctl

If you deployed with [`fpostctl`](https://github.com/featherpost/fpostctl#readme), these commands do
the same work as the docker commands above. Use `sudo` if the blog was set up
with the one-line install command. Add `--dir` if the folder is not
`/srv/featherpost`, or `--host <user@server>` to run from your own machine
(it does not use `sudo` on the server, so the SSH user needs access to the
folder and to Docker; otherwise use `ssh -t <user@server> sudo fpostctl …`).

| Task | Command |
|------|---------|
| Is the blog up? | `fpostctl status` |
| Logs, errors only, the last hour | `fpostctl logs --errors --since 1h` (`-f` follows, `--caddy` shows the proxy) |
| Check `.env` and the Compose file (5, 6) | `fpostctl config check` |
| Change a host name, or one domain and three (5) | `fpostctl change-host` |
| Restart after changing `.env` (5, 6) | `fpostctl restart` (a new container, so the new values apply) |
| Stop and start the blog (3) | `fpostctl stop`, `fpostctl start` |
| Look for a new version | `fpostctl update --check` (exit 10 when there is one) |
| Upgrade | `fpostctl update` |
| Roll back the last upgrade | `fpostctl rollback` |
| Copy the data before a risky change | `fpostctl snapshot` |
| List the copies | `fpostctl snapshots` |
| Restore a damaged database (3) | `fpostctl restore <snapshot>` (also puts back the snapshot's `.env`, Compose file and Caddyfile, and runs the version it names), or `fpostctl restore --from drive` (or `s3`) for an off-site backup, or `fpostctl restore --file featherpost-<stamp>.zip` for a full copy |
| Run a server command | `fpostctl run -- create-admin` |

An update pulls the new image, then takes a snapshot. The blog is down only
while the database is copied. `fpostctl` then waits up to 180 s for the container to be healthy and
up to 60 s for each host's `/healthz`, and rolls back by itself if either
fails. Snapshots sit in `snapshots/` in the deployment folder; the newest 5
are kept. They are on the same disk as the blog, so they do not replace the
off-site backups (see [Backups](../README.md#backups)).

What has no command: the disk (2), alerts (4) and the admin's own settings.
Use the steps above.

## 8. Reset before going live

While you try the blog out (themes, fonts, alert channels, a test logo, test
visits), settings and traces pile up. Settings › System › "Reset to defaults…"
(`/admin/settings/reset`, administrators only) puts the blog back the way it
was right after setup, so you can start for real. It cannot be undone in the
admin; recovery is the backup taken first.

**Cleared**

- Blog description, fonts and cover position; the logo, icon and cover images.
- The active theme (the built-in `default` comes back), every theme option and
  every uploaded theme (the folders are removed after the database change; one
  that cannot be removed is left for the "Orphan files" tool in Storage).
- Alert channels (email, Telegram) and the update check choice.
- View statistics, notifications, and the audit log, except the `site.reset`
  rows of earlier resets. One new `site.reset` row is written afterwards, with
  who ran it, which uploaded themes went (name and version) and how many
  settings, images, view rows, notifications and log rows.

**Kept**

- Posts with their revisions, drafts and the trash; the image library; the
  About page; the portfolio with its PDF and its links.
- Blog name, language and time zone.
- Members, invites, Google sign-in and sessions (nobody is signed out).
- Backups: the place, the schedule, the Drive or S3 connection and the backups
  already made.

**Steps**

1. Open Settings › System and choose "Reset to defaults…". The page lists what
   goes and what stays, with counts.
2. Look at the backup box:
   - "The backup of ... has the current state": go on.
   - "Back up before resetting": the button stays locked. Choose "Back up now";
     the page follows the run and unlocks the button when it has finished.
   - "No usable backup yet" (no place chosen, or the last backup failed): a
     warning with "Download an export". The reset is still allowed; download an
     export first if you want a way back.
3. Type the confirmation word the page shows, the blog name in capitals
   without accents, spaces or punctuation ("Ghi chép nhỏ" is `GHICHEPNHO`;
   `RESET` when the name has no Latin letter or digit), exactly, with no space
   before or after it, and choose "Reset to defaults". It is refused while a backup or a storage cleanup is running; try
   again afterwards.

The change is one transaction: it happens completely or not at all.

**Going back.** Restore the backup you took (or the export) as in
[section 3](#3-the-database-is-damaged), for example
`docker compose run --rm -it featherpost restore --snapshot <stamp> --force`,
or `fpostctl restore --from drive` / `--file <export.zip>` (section 7). Changes
made after that backup are lost.
