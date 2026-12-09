-- Sign-in by account name instead of email. Existing accounts keep their
-- email as the name; it stays unique ignoring case and can be changed in
-- Settings.

ALTER TABLE users RENAME COLUMN email TO username;
