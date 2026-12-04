-- 00009: posts table (slugpost core). Replaces Badger key prefixes:
-- post:<id>, idx:post:slug:*, idx:post:tok:*, idx:post:author:*,
-- idx:post:pub:*, idx:post:mod:pending:*, idx:post:dom:sl:*,
-- idx:post:dom:li:*.
--
-- Slug namespace is per-domain: UNIQUE(slug, domain) with '' = main app
-- replaces the two Badger slug indexes in one constraint.
-- IDs are TEXT ULIDs (public-facing, unguessable); author stays INTEGER
-- FK so anonymous posts (author_id NULL) survive user deletion.
-- scheduled_at/expires_at are INTEGER epoch seconds (same convention as
-- sessions.expires_at), compared by the background worker.
CREATE TABLE posts (
  id TEXT PRIMARY KEY,
  slug TEXT NOT NULL,
  domain TEXT NOT NULL DEFAULT '',
  content TEXT NOT NULL,
  title TEXT NOT NULL,
  format TEXT NOT NULL DEFAULT 'markdown',
  edit_token_hash TEXT NOT NULL UNIQUE,
  author_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  view_count INTEGER NOT NULL DEFAULT 0,
  description TEXT NOT NULL DEFAULT '',
  thumbnail TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'published',
  visibility TEXT NOT NULL DEFAULT 'public',
  password_hash TEXT NOT NULL DEFAULT '',
  moderation_status TEXT NOT NULL DEFAULT 'pending',
  scheduled_at INTEGER,
  expires_at INTEGER,
  created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
  last_viewed_at DATETIME
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_posts_slug_domain ON posts(slug, domain);
CREATE INDEX IF NOT EXISTS idx_posts_author ON posts(author_id, id);
CREATE INDEX IF NOT EXISTS idx_posts_status ON posts(status, scheduled_at);
CREATE INDEX IF NOT EXISTS idx_posts_moderation ON posts(moderation_status);
CREATE INDEX IF NOT EXISTS idx_posts_domain ON posts(domain);
