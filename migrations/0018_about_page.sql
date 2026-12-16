-- The About page: one post with placement 'about', kept out of every post
-- list. 'about_old' is a page replaced by one of the other kind; such a row
-- is always in the trash. At most one row is the About page.

ALTER TABLE posts ADD COLUMN placement TEXT NOT NULL DEFAULT 'post'
    CHECK (placement IN ('post', 'about', 'about_old'));

CREATE UNIQUE INDEX posts_one_about ON posts (placement) WHERE placement = 'about';

-- What belongs to the page beyond its post: when its content last changed,
-- the file name and revision (or version) of the last upload, and the PDF
-- (a file under pages/cv/, named by its hash). One row.
CREATE TABLE about_page (
    id                 INTEGER PRIMARY KEY CHECK (id = 1),
    content_changed_at TEXT,
    source_name        TEXT,
    source_content_id  INTEGER,
    pdf_sha256         TEXT,   -- SHA-256 of the file, lowercase hex
    pdf_name           TEXT,
    pdf_size           INTEGER,
    pdf_uploaded_at    TEXT,
    pdf_checked_at     TEXT,
    CHECK (
        (pdf_sha256 IS NULL) = (pdf_name IS NULL)
        AND (pdf_sha256 IS NULL) = (pdf_size IS NULL)
        AND (pdf_sha256 IS NULL) = (pdf_uploaded_at IS NULL)
        AND (pdf_sha256 IS NULL) = (pdf_checked_at IS NULL)
    )
) STRICT;

INSERT INTO about_page (id) VALUES (1);

-- Whatever saves the page, its content stamp moves: no code path can forget it.
CREATE TRIGGER about_content_changed
AFTER UPDATE OF current_revision_id, current_html_version_id ON posts
WHEN NEW.placement = 'about'
 AND (NEW.current_revision_id IS NOT OLD.current_revision_id
      OR NEW.current_html_version_id IS NOT OLD.current_html_version_id)
BEGIN
    UPDATE about_page SET content_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = 1;
END;

CREATE TRIGGER about_placed_update
AFTER UPDATE OF placement ON posts
WHEN NEW.placement = 'about'
BEGIN
    UPDATE about_page SET content_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = 1;
END;

CREATE TRIGGER about_placed_insert
AFTER INSERT ON posts
WHEN NEW.placement = 'about'
BEGIN
    UPDATE about_page SET content_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = 1;
END;

CREATE TRIGGER about_page_content_insert AFTER INSERT ON about_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER about_page_content_update AFTER UPDATE ON about_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER about_page_content_delete AFTER DELETE ON about_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
