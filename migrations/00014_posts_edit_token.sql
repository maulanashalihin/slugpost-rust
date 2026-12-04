-- 00014: raw edit token on posts (plaintext bearer, like v2's Badger
-- record). Lookups use edit_token_hash; the raw token is only ever shown
-- to the post owner (my-posts cards, publish response). Legacy rows keep
-- '' (their links survive in the original publish response only).
ALTER TABLE posts ADD COLUMN edit_token TEXT NOT NULL DEFAULT '';
