-- The blog's logo and page icon, stored with the database so every backup
-- and export carries them. One row per kind; bytes as uploaded (at most
-- 2 MB, checked by the application).

CREATE TABLE site_images (
    kind          TEXT PRIMARY KEY NOT NULL CHECK (kind IN ('logo', 'icon')),
    content_type  TEXT NOT NULL,
    bytes         BLOB NOT NULL,
    width         INTEGER NOT NULL,
    height        INTEGER NOT NULL,
    hash          TEXT NOT NULL,   -- SHA-256 of bytes, lowercase hex
    original_name TEXT NOT NULL,
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
