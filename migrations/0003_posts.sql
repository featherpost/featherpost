-- Rich-text posts, revisions, tags and the search index (milestone M3).
-- Columns for media covers (v0.3) and HTML posts (v0.2) are added by those
-- milestones.

CREATE TABLE posts (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT, -- never reused: audit rows name posts by ID
    kind                TEXT NOT NULL DEFAULT 'text' CHECK (kind IN ('text', 'html')),
    slug                TEXT UNIQUE,                 -- NULL while an untitled draft
    title               TEXT NOT NULL DEFAULT '',
    summary             TEXT NOT NULL DEFAULT '',
    status              TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'scheduled', 'published')),
    published_at        TEXT,
    author_id           INTEGER REFERENCES users(id) ON DELETE SET NULL,
    current_revision_id INTEGER,                     -- post_revisions.id, kept by services (no FK: circular)
    deleted_at          TEXT,
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE INDEX posts_public ON posts (status, published_at DESC) WHERE deleted_at IS NULL;

CREATE TABLE post_revisions (
    id            INTEGER PRIMARY KEY,
    post_id       INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    title         TEXT NOT NULL,
    content_json  TEXT NOT NULL,                     -- TipTap JSON, the source of truth
    body_html     TEXT NOT NULL,
    body_text     TEXT NOT NULL,
    fonts_used    TEXT NOT NULL DEFAULT '[]',        -- JSON array of font names
    is_autosave   INTEGER NOT NULL DEFAULT 0 CHECK (is_autosave IN (0, 1)),
    import_source TEXT,
    author_id     INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE INDEX post_revisions_post ON post_revisions (post_id, id DESC);
CREATE UNIQUE INDEX post_revisions_one_autosave ON post_revisions (post_id) WHERE is_autosave = 1;

CREATE TABLE tags (
    id   INTEGER PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL
) STRICT;

CREATE TABLE post_tags (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    tag_id  INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (post_id, tag_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX post_tags_tag ON post_tags (tag_id, post_id);

-- rowid = posts.id. Text is indexed after `đ` → `d` folding (services::search).
CREATE VIRTUAL TABLE posts_fts USING fts5(title, summary, body, tokenize = 'unicode61 remove_diacritics 2');
