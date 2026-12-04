-- 00007: Google OAuth account linking (nullable; NULL = password-only user).
-- SQLite forbids UNIQUE in ADD COLUMN, so uniqueness comes from the index
-- (NULLs stay distinct, so many unlinked users coexist — same semantics
-- as slugpost Go 00011 and dulak's partial unique index).
ALTER TABLE users ADD COLUMN google_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_users_google_id ON users(google_id);
