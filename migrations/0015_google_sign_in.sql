-- Google sign-in and email-bound invites (milestone M17).

CREATE TABLE user_identities (
    id            INTEGER PRIMARY KEY,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider      TEXT NOT NULL CHECK (provider IN ('google')),
    subject       TEXT NOT NULL,                 -- the OIDC `sub`
    email         TEXT NOT NULL,                 -- last seen, a label only
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_login_at TEXT,
    UNIQUE (provider, subject),
    UNIQUE (user_id, provider)
) STRICT;

ALTER TABLE account_links ADD COLUMN email TEXT;  -- invites from M17 on

-- Links are content for backups; signing in only sets last_login_at, which is not.
CREATE TRIGGER user_identities_content_insert AFTER INSERT ON user_identities
BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
-- UPDATE OF fires whenever the column is in the SET list, so compare values:
-- a sign-in rewrites the same address and must not count.
CREATE TRIGGER user_identities_content_update AFTER UPDATE ON user_identities
WHEN OLD.id IS NOT NEW.id OR OLD.user_id IS NOT NEW.user_id OR OLD.provider IS NOT NEW.provider
    OR OLD.subject IS NOT NEW.subject OR OLD.email IS NOT NEW.email
    OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER user_identities_content_delete AFTER DELETE ON user_identities
BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
