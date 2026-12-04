-- 00008: slugpost user profile columns (avatar, website, personal API
-- key hash, default publish domain). NULL api_key_hash = no key generated.
ALTER TABLE users ADD COLUMN avatar TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN website TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN api_key_hash TEXT;
ALTER TABLE users ADD COLUMN default_domain TEXT NOT NULL DEFAULT '';
