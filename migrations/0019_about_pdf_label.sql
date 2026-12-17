-- The text of the About page's download button, set by the owner (at most
-- 40 characters); NULL for the theme's own ("Download PDF"). It outlives a
-- removed or replaced PDF and goes with the page when the page is deleted.
ALTER TABLE about_page ADD COLUMN pdf_label TEXT;
