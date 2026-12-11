-- 0011_storage_notifications.sql: in-admin notifications and their email /
-- Telegram deliveries, storage cleanup runs, and the recompression mark.
CREATE TABLE notifications (
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL,   -- disk.level, post.scheduled_published, theme.installed, cleanup.finished, update.available
    severity   TEXT NOT NULL CHECK (severity IN ('info', 'warning', 'critical')),
    params     TEXT NOT NULL DEFAULT '{}',   -- JSON for the catalog strings and the link
    read_at    TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE INDEX notifications_created ON notifications (created_at DESC, id DESC);
CREATE INDEX notifications_unread ON notifications (id) WHERE read_at IS NULL;

CREATE TABLE notification_deliveries (
    id              INTEGER PRIMARY KEY,
    notification_id INTEGER NOT NULL REFERENCES notifications(id) ON DELETE CASCADE,
    channel         TEXT NOT NULL CHECK (channel IN ('email', 'telegram')),
    status          TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'sent', 'failed')),
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_try_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_error      TEXT,
    sent_at         TEXT
) STRICT;
CREATE INDEX notification_deliveries_due ON notification_deliveries (next_try_at) WHERE status = 'pending';

CREATE TABLE cleanup_runs (
    id          INTEGER PRIMARY KEY,
    tool        TEXT NOT NULL,     -- unused_images, trash, revisions, recompress, orphans, vacuum
    status      TEXT NOT NULL CHECK (status IN ('running', 'done', 'failed', 'interrupted')),
    items       TEXT NOT NULL,     -- JSON array of the IDs/paths confirmed
    total       INTEGER NOT NULL,
    done        INTEGER NOT NULL DEFAULT 0,
    skipped     INTEGER NOT NULL DEFAULT 0,
    freed_bytes INTEGER NOT NULL DEFAULT 0,
    error       TEXT,
    started_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    started_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    finished_at TEXT
) STRICT;
CREATE UNIQUE INDEX cleanup_runs_one_running ON cleanup_runs (status) WHERE status = 'running';

ALTER TABLE media ADD COLUMN recompressed_at TEXT;
