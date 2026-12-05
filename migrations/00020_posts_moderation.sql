-- 00020: moderation verdict storage for the in-process AI reviewer.
-- moderation_status stays free TEXT ('pending' default, 'verified',
-- 'quarantined' set by the reviewer or an admin) — no schema change is
-- needed for the quarantine state itself. These columns carry the
-- reviewer's verdict shown in /admin/review: label (abuse category),
-- reason (English, one line), and moderated_at (epoch seconds, same
-- convention as scheduled_at/expires_at). '' = never reviewed.
ALTER TABLE posts ADD COLUMN moderation_label TEXT NOT NULL DEFAULT '';
ALTER TABLE posts ADD COLUMN moderation_reason TEXT NOT NULL DEFAULT '';
ALTER TABLE posts ADD COLUMN moderated_at INTEGER;
