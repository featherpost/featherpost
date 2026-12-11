-- 0010_media_library.sql: image variants, cleaning state, post covers.
ALTER TABLE media ADD COLUMN variants TEXT;              -- JSON, NULL = not processed
ALTER TABLE media ADD COLUMN variant_error TEXT;
ALTER TABLE media ADD COLUMN variant_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE media ADD COLUMN clean INTEGER NOT NULL DEFAULT 0 CHECK (clean IN (0, 1));
CREATE INDEX media_created ON media (created_at DESC, id DESC);
CREATE INDEX media_pending ON media (id) WHERE variants IS NULL OR clean = 0;
ALTER TABLE posts ADD COLUMN cover_media_id INTEGER REFERENCES media(id) ON DELETE RESTRICT;
