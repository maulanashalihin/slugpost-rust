-- 00021: provenance for AI-fetched stock photos (builder find_images).
-- One row per distinct hotlinked image URL served by /api/ai/images,
-- so published pages can carry license attribution and a takedown can
-- find every post using a given URL. blocked=1 removes the image from
-- future search results and rejects publishes that embed it.
CREATE TABLE ai_image_sources (
  id INTEGER PRIMARY KEY,
  url TEXT NOT NULL UNIQUE,
  source_url TEXT NOT NULL DEFAULT '',
  creator TEXT NOT NULL DEFAULT '',
  license_name TEXT NOT NULL DEFAULT '',
  license_url TEXT NOT NULL DEFAULT '',
  source TEXT NOT NULL DEFAULT '',
  width INTEGER NOT NULL DEFAULT 0,
  height INTEGER NOT NULL DEFAULT 0,
  query TEXT NOT NULL DEFAULT '',
  user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  blocked INTEGER NOT NULL DEFAULT 0,
  created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_aiimg_blocked ON ai_image_sources(blocked);
CREATE INDEX IF NOT EXISTS idx_aiimg_user ON ai_image_sources(user_id);
