-- 0009_media.sql: stored images (pulled forward from v0.3 for import).
-- Files live in DATA_DIR/media/<path>; the same bytes are one file and one
-- row (content-addressed by sha256), and a file is never rewritten.
CREATE TABLE media (
    id            INTEGER PRIMARY KEY,
    sha256        TEXT NOT NULL UNIQUE,            -- lowercase hex of the bytes
    path          TEXT NOT NULL UNIQUE,            -- 'aa/<sha256>.<ext>' under DATA_DIR/media
    kind          TEXT NOT NULL DEFAULT 'image' CHECK (kind IN ('image')),
    mime          TEXT NOT NULL CHECK (mime IN ('image/png', 'image/jpeg', 'image/gif', 'image/webp')),
    size_bytes    INTEGER NOT NULL,
    width         INTEGER NOT NULL,
    height        INTEGER NOT NULL,
    original_name TEXT NOT NULL,
    alt           TEXT NOT NULL DEFAULT '',
    uploaded_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

-- Which posts use which file. Rows are only added while a post exists
-- (older revisions can be restored); they go with the post on purge.
CREATE TABLE post_media (
    post_id  INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE RESTRICT,
    PRIMARY KEY (post_id, media_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX post_media_media ON post_media (media_id, post_id);
