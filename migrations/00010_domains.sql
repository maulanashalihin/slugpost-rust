-- 00010: verified custom domains. Replaces Badger domain:<host> +
-- idx:user:dom:<uid>:<host>. Host is stored normalized (lowercase, no port
-- handling here — done in app code). homepage_* renders a post at the
-- domain root; NULL post = no homepage set.
CREATE TABLE domains (
  host TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  homepage_post_id TEXT REFERENCES posts(id) ON DELETE SET NULL,
  homepage_slug TEXT NOT NULL DEFAULT '',
  verified_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
  created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_domains_user ON domains(user_id);
