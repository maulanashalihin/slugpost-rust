-- 00015: store the raw pending-domain verify token alongside its hash.
-- The setup UI must display the verify URL (scheme + host + token), so the
-- raw token is kept until promotion (edit_token precedent: raw copy for
-- owner flows, hash for lookups). Rows expire in 24h via purge.
ALTER TABLE pending_domains ADD COLUMN token TEXT NOT NULL DEFAULT '';
