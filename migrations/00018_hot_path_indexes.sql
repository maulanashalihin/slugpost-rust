-- 00018: hot-path indexes missed in the initial port.
-- users.api_key_hash: by_api_key_hash runs on EVERY REST API request
-- (Authorization: Bearer slugpost_*); without an index each call scans
-- the whole users table. UNIQUE with NULLs distinct (same semantics as
-- idx_users_google_id): NULL = no key generated, many users coexist.
-- posts.expires_at: sweep() deletes expired rows on every boot + worker
-- tick; posts is the largest table, so the unindexed DELETE was a full
-- scan each time.
-- pending_domains.user_id: /setting/domains lists a user's pending rows;
-- sessions.user_id: password change deletes all of a user's sessions.
-- Both tables are tiny, but the indexes are one-liners with no downside.
CREATE UNIQUE INDEX IF NOT EXISTS idx_users_api_key_hash ON users(api_key_hash);
CREATE INDEX IF NOT EXISTS idx_posts_expires_at ON posts(expires_at);
CREATE INDEX IF NOT EXISTS idx_pending_domains_user ON pending_domains(user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);
