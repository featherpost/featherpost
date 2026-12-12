-- Three roles and invite links (milestone M16).

ALTER TABLE users ADD COLUMN last_login_at TEXT;

CREATE TABLE account_links (
    id          INTEGER PRIMARY KEY,
    kind        TEXT NOT NULL CHECK (kind IN ('invite', 'reset')),
    token_hash  TEXT NOT NULL UNIQUE,
    user_id     INTEGER REFERENCES users(id) ON DELETE CASCADE,
    display_name TEXT,
    role        TEXT CHECK (role IN ('admin', 'editor', 'author')),
    created_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    expires_at  TEXT NOT NULL,
    used_at     TEXT,
    revoked_at  TEXT
) STRICT;

ALTER TABLE notifications ADD COLUMN user_id INTEGER REFERENCES users(id) ON DELETE CASCADE;

-- Signing in only sets last_login_at; that is not a content change for the backup job.
DROP TRIGGER users_content_update;
CREATE TRIGGER users_content_update
AFTER UPDATE OF id, username, display_name, password_hash, role, locale, color_mode,
    password_changed_at, disabled_at, created_at, updated_at ON users
BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
