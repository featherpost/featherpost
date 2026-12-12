-- 0012_backups.sql: backup runs, the remote objects this blog wrote, and the
-- content change counter that lets a scheduled run skip when nothing changed.
-- One row per backup attempt, kept 90 days (the hourly maintenance job).
CREATE TABLE backup_runs (
    id            INTEGER PRIMARY KEY,
    kind          TEXT NOT NULL CHECK (kind IN ('scheduled', 'manual', 'restore_check')),
    status        TEXT NOT NULL CHECK (status IN ('running', 'success', 'skipped', 'failed', 'interrupted')),
    destination   TEXT NOT NULL,             -- drive | s3
    stamp         TEXT,                       -- the backup's stamp (success, restore_check: the one checked)
    db_bytes      INTEGER NOT NULL DEFAULT 0, -- snapshot size sent
    files_new     INTEGER NOT NULL DEFAULT 0,
    files_dropped INTEGER NOT NULL DEFAULT 0, -- changed or gone while read; sent next time
    bytes_sent    INTEGER NOT NULL DEFAULT 0,
    removed       INTEGER NOT NULL DEFAULT 0, -- backups deleted by retention
    freed_bytes   INTEGER NOT NULL DEFAULT 0,
    error         TEXT,                       -- stable code or text, no secrets
    started_by    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    started_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    finished_at   TEXT
) STRICT;
CREATE UNIQUE INDEX backup_runs_one_running ON backup_runs (status) WHERE status = 'running';
CREATE INDEX backup_runs_started ON backup_runs (started_at DESC, id DESC);

-- Remote objects this blog wrote and has not deleted.
CREATE TABLE backup_objects (
    id          INTEGER PRIMARY KEY,
    destination TEXT NOT NULL,
    chain       TEXT NOT NULL,     -- destination + place + key_id + chain start stamp
    kind        TEXT NOT NULL CHECK (kind IN ('snapshot', 'manifest', 'pack')),
    name        TEXT NOT NULL,     -- relative name, e.g. packs/…-1.zip.age
    remote_id   TEXT,              -- Drive file id; NULL for S3
    stamp       TEXT NOT NULL,
    size        INTEGER NOT NULL,
    sha256      TEXT NOT NULL,
    unreadable  INTEGER NOT NULL DEFAULT 0,  -- manifest whose content is unknown (other key), see retention
    UNIQUE (destination, name)
) STRICT;

-- Packs each kept backup needs (manifest object → pack object).
CREATE TABLE backup_manifest_packs (
    manifest_id INTEGER NOT NULL REFERENCES backup_objects(id) ON DELETE CASCADE,
    pack_id     INTEGER NOT NULL REFERENCES backup_objects(id),
    PRIMARY KEY (manifest_id, pack_id)
) STRICT;

-- Files already sent in the current chain.
CREATE TABLE backup_files (
    path     TEXT PRIMARY KEY,     -- relative to DATA_DIR
    size     INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    pack_id  INTEGER NOT NULL REFERENCES backup_objects(id)
) STRICT;

-- Content change counter for "skip when nothing changed".
CREATE TABLE content_version (id INTEGER PRIMARY KEY CHECK (id = 1), seq INTEGER NOT NULL);
INSERT INTO content_version VALUES (1, 0);

-- Every write to a content table bumps the counter. Not counted: sessions,
-- audit_log, notifications, notification_deliveries, cleanup_runs, backup_*.
CREATE TRIGGER users_content_insert AFTER INSERT ON users BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER users_content_update AFTER UPDATE ON users BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER users_content_delete AFTER DELETE ON users BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER posts_content_insert AFTER INSERT ON posts BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER posts_content_update AFTER UPDATE ON posts BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER posts_content_delete AFTER DELETE ON posts BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_revisions_content_insert AFTER INSERT ON post_revisions BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_revisions_content_update AFTER UPDATE ON post_revisions BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_revisions_content_delete AFTER DELETE ON post_revisions BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER tags_content_insert AFTER INSERT ON tags BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER tags_content_update AFTER UPDATE ON tags BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER tags_content_delete AFTER DELETE ON tags BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_tags_content_insert AFTER INSERT ON post_tags BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_tags_content_update AFTER UPDATE ON post_tags BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_tags_content_delete AFTER DELETE ON post_tags BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER site_images_content_insert AFTER INSERT ON site_images BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER site_images_content_update AFTER UPDATE ON site_images BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER site_images_content_delete AFTER DELETE ON site_images BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER themes_content_insert AFTER INSERT ON themes BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER themes_content_update AFTER UPDATE ON themes BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER themes_content_delete AFTER DELETE ON themes BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER html_page_versions_content_insert AFTER INSERT ON html_page_versions BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER html_page_versions_content_update AFTER UPDATE ON html_page_versions BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER html_page_versions_content_delete AFTER DELETE ON html_page_versions BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER media_content_insert AFTER INSERT ON media BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER media_content_update AFTER UPDATE ON media BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER media_content_delete AFTER DELETE ON media BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_media_content_insert AFTER INSERT ON post_media BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_media_content_update AFTER UPDATE ON post_media BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER post_media_content_delete AFTER DELETE ON post_media BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;

-- Settings count too, except the keys the app rewrites on its own.
CREATE TRIGGER settings_content_insert AFTER INSERT ON settings
WHEN NEW.key NOT IN ('storage_snapshot') AND NEW.key NOT LIKE 'alert_disk_%' AND NEW.key NOT LIKE 'update_%' AND NEW.key NOT LIKE 'backup_%'
BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER settings_content_update AFTER UPDATE ON settings
WHEN NEW.key NOT IN ('storage_snapshot') AND NEW.key NOT LIKE 'alert_disk_%' AND NEW.key NOT LIKE 'update_%' AND NEW.key NOT LIKE 'backup_%'
BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER settings_content_delete AFTER DELETE ON settings
WHEN OLD.key NOT IN ('storage_snapshot') AND OLD.key NOT LIKE 'alert_disk_%' AND OLD.key NOT LIKE 'update_%' AND OLD.key NOT LIKE 'backup_%'
BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
