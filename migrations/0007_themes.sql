-- Uploaded themes, installed side by side under DATA_DIR/themes/<name>/<version>/.
-- The built-in theme has no row. The `active_theme` setting names the live
-- one (`default` or `name@version`); saved options live in the
-- `theme_options.<name>` setting, shared by every version of a name.

CREATE TABLE themes (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    name         TEXT NOT NULL,
    version      TEXT NOT NULL,   -- MAJOR.MINOR.PATCH
    size_bytes   INTEGER NOT NULL, -- unpacked files, in bytes
    file_count   INTEGER NOT NULL,
    sha256       TEXT NOT NULL,   -- of the uploaded zip, lowercase hex
    installed_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    installed_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    UNIQUE (name, version)
) STRICT;
