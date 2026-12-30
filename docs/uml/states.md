# State machine diagrams

Every status column or lifecycle in the code has a diagram here. A transition that is not drawn is a bug.

## 1. Post

`posts.status` plus `posts.deleted_at`. Trash is orthogonal to status: a post keeps its status while in the trash and gets it back on restore.

```mermaid
stateDiagram-v2
    [*] --> draft : create / import confirmed
    draft --> draft : save, autosave
    draft --> scheduled : schedule(at > now)
    draft --> published : publish
    scheduled --> draft : unschedule
    scheduled --> published : scheduler, at <= now
    published --> draft : unpublish
    published --> published : edit (new revision)

    state "in trash (deleted_at set)" as trashed
    draft --> trashed : delete
    scheduled --> trashed : delete
    published --> trashed : delete
    trashed --> draft : restore (was draft or scheduled)
    trashed --> published : restore (was published)
    trashed --> [*] : purge (confirmed, audited)
```

`posts.placement` says whether a row is an ordinary post (`post`), the About page (`about`, at most one) or a page that was replaced or deleted (`about_old`, always in the trash). The About page is never scheduled, and it leaves only through "Delete page" or a replacement. Uploading content of the other kind swaps the row:

```mermaid
stateDiagram-v2
    [*] --> post : create
    post --> about : started blank, or first upload (the new row is a draft)
    about --> about : upload of the same kind (new revision or version, status kept)
    about --> about_old : upload of the other kind (old row: draft, in trash; the new row takes its status and date)
    about --> about_old : Delete page (draft, in trash)
    about_old --> post : restore (ordinary draft)
    about_old --> [*] : purge
    post --> [*] : purge (see Post)
```

The portfolio works the same way with `portfolio` and `portfolio_old`. It is always HTML, so an upload is always a new version of the same row; only "Delete page" makes a `portfolio_old`, and removes the PDF.

Rules: public queries show only `published` posts with `deleted_at IS NULL`; a scheduled post that is trashed is not published by the scheduler; nothing reaches the final state automatically.

`published_at` (impl., `services::posts`): set to now by publish and to the chosen time by schedule (which may also move a scheduled post); kept by unpublish, so publishing again restores the original date; set to NULL by unschedule and by restoring a scheduled post; unchanged when a published post is edited. Publishing or scheduling needs a title. Autosave never changes the published content: only a manual save moves `current_revision_id`.

## 2. Import

An import session under `DATA_DIR/tmp/import-<id>/` (`id` = 32 lowercase hex), recorded in its `meta.json` ([architecture §6.2](../architecture.md#62-import-folder-zip-md-html-impl)). Only its owner sees it, and one for the About page (`target: "about"`) only while they may manage the blog; a session that is not `open` or `confirmed` is gone (`404`).

```mermaid
stateDiagram-v2
    [*] --> uploading : POST /admin/import (slot taken, body streamed)
    uploading --> [*] : refused (type, size, no entry, unsafe zip, too many images): folder removed, 422
    uploading --> open : analysed, report.json written
    open --> open : POST …/entry (change entry, may switch kind)
    open --> open : POST …/files (add missing images, report rebuilt)
    open --> confirmed : POST …/confirm (draft created, or the content of the About page or the portfolio replaced)
    confirmed --> confirmed : POST …/confirm again (same post)
    open --> [*] : POST …/cancel, a 4th upload of the user, or 24 h (maintenance)
    confirmed --> [*] : 24 h (maintenance)
```

A confirmed session keeps only `meta.json` (`state: "confirmed"`, the post id), so a repeated confirm or a reload of the report goes to the post (or to Blog › About). A session left in `uploading` by a client that disconnected keeps only `meta.json` until it is the oldest of three or 24 hours old.

## 3. Theme version

One installed version under `data/themes/<name>/<version>/` ([architecture §6.3](../architecture.md#63-theme-activation-impl)).

```mermaid
stateDiagram-v2
    [*] --> validating : upload
    validating --> failed : bad manifest, template error, fixture render error
    validating --> installed : all checks pass
    failed --> [*]
    installed --> previewing : preview token issued
    previewing --> installed : token expires
    installed --> active : activate
    previewing --> active : activate
    active --> installed : another version or theme activated
    active --> active : options changed
    installed --> [*] : delete (never the active one)
    active --> [*] : reset to defaults (the built-in theme becomes active)
```

Only one version of one theme is `active` at a time. If a page fails to render with the active theme, that request falls back to the built-in theme and the failure is logged once and raises one `theme.render_failed` notice; the state does not change.

## 4. Storage level

Computed by the storage monitor every 10 minutes and before each upload ([system design §8](../system-design.md#8-storage-backup-and-alerts)). The level follows the reading directly, so it can also jump more than one step; the alerts are damped instead (below).

```mermaid
stateDiagram-v2
    [*] --> ok
    ok --> warning : used >= 80 %
    warning --> ok : used < 80 %
    warning --> critical : used >= 90 %
    critical --> warning : used < 90 %
    critical --> blocked : used >= 95 % or free < 500 MB
    blocked --> critical : used < 95 % and free >= 500 MB
    note right of blocked
        Uploads refused (API 507, admin forms 422).
        Text editing keeps working.
    end note
```

Going up raises one notice at once, except from `ok` to `warning` within 6 hours of the last notice, which waits. Returning to `ok` raises one "back to normal" notice at once; any other step down is announced only once 6 hours have passed since the last notice. Notices show in the admin, and go out by email and Telegram when those are switched on.

## 5. Admin session

```mermaid
stateDiagram-v2
    [*] --> active : sign-in (new random ID)
    active --> active : request (idle timer reset)
    active --> expired : idle 7 days or 30 days since sign-in
    active --> revoked : sign-out, password change elsewhere, user disabled
    expired --> [*] : row deleted by maintenance
    revoked --> [*] : row deleted immediately
```

See [security.md §4.2](../security.md#42-sessions-and-cookies).

## 6. Pull request

The rules are in [conventions §6.1](../conventions.md#61-pull-request-flow).

```mermaid
stateDiagram-v2
    [*] --> draft : open as draft
    [*] --> ready : open ready
    draft --> ready : work done
    ready --> draft : back to work
    ready --> merged : CI green, squash merge
    draft --> closed : abandoned
    ready --> closed : rejected or abandoned
    closed --> draft : reopened
    merged --> [*]
    closed --> [*]
```

## 7. Background runs and deliveries

`cleanup_runs.status` (a storage tool's run; one `running` at a time):

```mermaid
stateDiagram-v2
    [*] --> running : started from the Storage page
    running --> done
    running --> failed
    running --> interrupted : found running at the next start
```

`backup_runs.status`. Finished rows are deleted after 90 days.

```mermaid
stateDiagram-v2
    [*] --> running : scheduled, "Back up now", restore check or export
    running --> success
    running --> skipped : scheduled, nothing changed
    running --> failed
    running --> interrupted : found running at the next start
```

`notification_deliveries.status` (one email or Telegram message of a notice):

```mermaid
stateDiagram-v2
    [*] --> pending : notice raised, channel on
    pending --> sent
    pending --> pending : failed try, waits 1 min, 5 min, 30 min, 2 h, 6 h
    pending --> failed : 6th failure, or the channel is off or has no recipient
```

## 8. Invite and reset link

`account_links`: the state follows from `used_at`, `revoked_at` and `expires_at`; there is no status column.

```mermaid
stateDiagram-v2
    [*] --> live : created (invite 48 h, reset 1 h)
    live --> used : accepted, or the password was reset
    live --> revoked : revoked, renewed or replaced by a newer link
    live --> expired : time is up
    used --> [*] : maintenance, after 90 days
    revoked --> [*] : maintenance, after 90 days
    expired --> [*] : maintenance, after 90 days
```
