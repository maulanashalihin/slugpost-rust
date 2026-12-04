-- 00012: uploaded media assets. Replaces Badger asset:<id> +
-- idx:asset:user:<uid>:<id>. IDs are TEXT ULIDs so /media/* URLs are not
-- guessable. S3 object deletion stays a service-layer side effect.
CREATE TABLE assets (
  id TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  type TEXT NOT NULL DEFAULT '',
  url TEXT NOT NULL DEFAULT '',
  mime_type TEXT NOT NULL DEFAULT '',
  name TEXT NOT NULL DEFAULT '',
  size INTEGER NOT NULL DEFAULT 0,
  s3_key TEXT NOT NULL DEFAULT '',
  created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_assets_user ON assets(user_id, id);
