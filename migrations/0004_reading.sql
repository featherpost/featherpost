-- Reading aids computed when a revision is saved: word count and the
-- h2/h3 outline (JSON array of {level, id, text}).
ALTER TABLE post_revisions ADD COLUMN word_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE post_revisions ADD COLUMN outline_json TEXT NOT NULL DEFAULT '[]';

-- Space-count approximation for existing rows; the next save stores exact counts.
UPDATE post_revisions SET word_count =
    length(trim(body_text)) - length(replace(trim(body_text), ' ', '')) + (trim(body_text) <> '');
