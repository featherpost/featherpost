-- 0013_backup_export.sql: backup_runs accepts the 'export' kind (a full copy
-- built for download). SQLite cannot change a CHECK in place, so the table is
-- rebuilt; no other table references it.
CREATE TABLE backup_runs_new (
    id            INTEGER PRIMARY KEY,
    kind          TEXT NOT NULL CHECK (kind IN ('scheduled', 'manual', 'restore_check', 'export')),
    status        TEXT NOT NULL CHECK (status IN ('running', 'success', 'skipped', 'failed', 'interrupted')),
    destination   TEXT NOT NULL,             -- drive | s3 | download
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
INSERT INTO backup_runs_new (id, kind, status, destination, stamp, db_bytes, files_new, files_dropped,
                             bytes_sent, removed, freed_bytes, error, started_by, started_at, finished_at)
SELECT id, kind, status, destination, stamp, db_bytes, files_new, files_dropped,
       bytes_sent, removed, freed_bytes, error, started_by, started_at, finished_at
FROM backup_runs;
DROP TABLE backup_runs;
ALTER TABLE backup_runs_new RENAME TO backup_runs;
CREATE UNIQUE INDEX backup_runs_one_running ON backup_runs (status) WHERE status = 'running';
CREATE INDEX backup_runs_started ON backup_runs (started_at DESC, id DESC);
