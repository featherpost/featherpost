-- The portfolio: a second special post, with placement 'portfolio', kept out
-- of every post list like the About page. 'portfolio_old' is a deleted one,
-- always in the trash. The PDF moves here from the About page.

-- SQLite cannot change a CHECK in place, so the column is replaced; what
-- names it goes first and comes back below. Rows keep their `updated_at`.
DROP TRIGGER about_content_changed;
DROP TRIGGER about_placed_update;
DROP TRIGGER about_placed_insert;
DROP INDEX posts_one_about;

ALTER TABLE posts RENAME COLUMN placement TO placement_before_0021;
ALTER TABLE posts ADD COLUMN placement TEXT NOT NULL DEFAULT 'post'
    CHECK (placement IN ('post', 'about', 'about_old', 'portfolio', 'portfolio_old'));
UPDATE posts SET placement = placement_before_0021 WHERE placement_before_0021 != 'post';
ALTER TABLE posts DROP COLUMN placement_before_0021;

CREATE UNIQUE INDEX posts_one_about ON posts (placement) WHERE placement = 'about';
CREATE UNIQUE INDEX posts_one_portfolio ON posts (placement) WHERE placement = 'portfolio';

-- What belongs to the portfolio beyond its post: when its content last
-- changed, the file name and version of the last upload, the PDF (a file
-- under pages/cv/, named by its hash) with its button's text, and the two
-- links between the page and the blog. One row.
CREATE TABLE portfolio_page (
    id                 INTEGER PRIMARY KEY CHECK (id = 1),
    content_changed_at TEXT,
    source_name        TEXT,
    source_content_id  INTEGER,
    pdf_sha256         TEXT,   -- SHA-256 of the file, lowercase hex
    pdf_name           TEXT,
    pdf_size           INTEGER,
    pdf_uploaded_at    TEXT,
    pdf_checked_at     TEXT,
    pdf_label          TEXT,   -- the button's text; NULL for the default
    -- The PDF came from the About page and was not replaced since.
    pdf_from_about     INTEGER NOT NULL DEFAULT 0 CHECK (pdf_from_about IN (0, 1)),
    link_to_blog       INTEGER NOT NULL DEFAULT 1 CHECK (link_to_blog IN (0, 1)),
    in_blog_menu       INTEGER NOT NULL DEFAULT 1 CHECK (in_blog_menu IN (0, 1)),
    host               TEXT,   -- the page's own domain; NULL: /portfolio of the blog
    CHECK (
        (pdf_sha256 IS NULL) = (pdf_name IS NULL)
        AND (pdf_sha256 IS NULL) = (pdf_size IS NULL)
        AND (pdf_sha256 IS NULL) = (pdf_uploaded_at IS NULL)
        AND (pdf_sha256 IS NULL) = (pdf_checked_at IS NULL)
    )
) STRICT;

INSERT INTO portfolio_page
    (id, pdf_sha256, pdf_name, pdf_size, pdf_uploaded_at, pdf_checked_at, pdf_label, pdf_from_about)
SELECT 1, pdf_sha256, pdf_name, pdf_size, pdf_uploaded_at, pdf_checked_at, pdf_label,
       pdf_sha256 IS NOT NULL
FROM about_page WHERE id = 1;

-- The About page without the PDF columns (dropping the table drops its
-- triggers).
CREATE TABLE about_page_new (
    id                 INTEGER PRIMARY KEY CHECK (id = 1),
    content_changed_at TEXT,
    source_name        TEXT,
    source_content_id  INTEGER
) STRICT;
INSERT INTO about_page_new SELECT id, content_changed_at, source_name, source_content_id FROM about_page;
DROP TABLE about_page;
ALTER TABLE about_page_new RENAME TO about_page;

-- Whatever saves a page, its content stamp moves: no code path can forget it.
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

CREATE TRIGGER portfolio_content_changed
AFTER UPDATE OF current_revision_id, current_html_version_id ON posts
WHEN NEW.placement = 'portfolio'
 AND (NEW.current_revision_id IS NOT OLD.current_revision_id
      OR NEW.current_html_version_id IS NOT OLD.current_html_version_id)
BEGIN
    UPDATE portfolio_page SET content_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = 1;
END;

CREATE TRIGGER portfolio_placed_update
AFTER UPDATE OF placement ON posts
WHEN NEW.placement = 'portfolio'
BEGIN
    UPDATE portfolio_page SET content_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = 1;
END;

CREATE TRIGGER portfolio_placed_insert
AFTER INSERT ON posts
WHEN NEW.placement = 'portfolio'
BEGIN
    UPDATE portfolio_page SET content_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = 1;
END;

CREATE TRIGGER about_page_content_insert AFTER INSERT ON about_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER about_page_content_update AFTER UPDATE ON about_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER about_page_content_delete AFTER DELETE ON about_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER portfolio_page_content_insert AFTER INSERT ON portfolio_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER portfolio_page_content_update AFTER UPDATE ON portfolio_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
CREATE TRIGGER portfolio_page_content_delete AFTER DELETE ON portfolio_page BEGIN UPDATE content_version SET seq = seq + 1 WHERE id = 1; END;
