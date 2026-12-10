-- Static HTML posts (milestone M8). An HTML post is a `posts` row with
-- kind 'html'; each upload is an immutable version whose files live in
-- DATA_DIR/pages/<post_id>/v<version>/ (the folder is derived from the row,
-- not stored). The post names its live version in current_html_version_id.

ALTER TABLE posts ADD COLUMN display_mode TEXT NOT NULL DEFAULT 'embedded'
    CHECK (display_mode IN ('embedded', 'fullscreen'));
ALTER TABLE posts ADD COLUMN current_html_version_id INTEGER; -- html_page_versions.id, kept by services (no FK: circular)

CREATE TABLE html_page_versions (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    post_id    INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    version    INTEGER NOT NULL,                -- 1, 2, … per post
    entry_file TEXT NOT NULL,                   -- path of the entry page inside the version folder
    file_count INTEGER NOT NULL,                -- files stored
    size_bytes INTEGER NOT NULL,                -- stored files, in bytes
    sha256     TEXT NOT NULL,                   -- of the upload, lowercase hex
    skipped    TEXT NOT NULL DEFAULT '[]',      -- JSON array of paths not stored (type not allowed)
    word_count INTEGER NOT NULL DEFAULT 0,      -- words of the entry page's visible text (reading time)
    excerpt    TEXT NOT NULL DEFAULT '',        -- start of that text, <= 300 chars, cut at a word boundary
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    UNIQUE (post_id, version)
) STRICT;
