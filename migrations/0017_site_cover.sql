-- The blog's cover image: a third kind of site image, shown at the top of
-- the front page and used as the front page's share image. SQLite cannot
-- change a CHECK constraint, so the table is rebuilt with 'cover' allowed;
-- dropping the old table drops its content_version triggers, which are
-- created again on the new one. Which part of the cover stays in view
-- (top, center or bottom) is the setting `site_cover_position`.

CREATE TABLE site_images_new (
    kind          TEXT PRIMARY KEY NOT NULL CHECK (kind IN ('logo', 'icon', 'cover')),
    content_type  TEXT NOT NULL,
    bytes         BLOB NOT NULL,
    width         INTEGER NOT NULL,
    height        INTEGER NOT NULL,
    hash          TEXT NOT NULL,   -- SHA-256 of bytes, lowercase hex
    original_name TEXT NOT NULL,
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

INSERT INTO site_images_new (kind, content_type, bytes, width, height, hash, original_name, updated_at)
SELECT kind, content_type, bytes, width, height, hash, original_name, updated_at FROM site_images;

DROP TABLE site_images;
ALTER TABLE site_images_new RENAME TO site_images;

CREATE TRIGGER site_images_content_insert AFTER INSERT ON site_images BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER site_images_content_update AFTER UPDATE ON site_images BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER site_images_content_delete AFTER DELETE ON site_images BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
