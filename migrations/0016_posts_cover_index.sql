-- An index on posts.cover_media_id. The media library's "used" and
-- "only trashed posts use it" checks look posts up by cover for every
-- media row (the storage monitor runs the second every 10 minutes), and
-- deleting a media row checks its ON DELETE RESTRICT reference: without
-- it, each was a scan of every post.

CREATE INDEX posts_cover ON posts (cover_media_id) WHERE cover_media_id IS NOT NULL;
