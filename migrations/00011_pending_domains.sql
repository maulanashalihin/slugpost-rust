-- 00011: pending custom-domain verifications. Replaces Badger
-- domain:pending:<host>. Token is stored hashed (SHA256); verification
-- compares in constant time. Expired rows are purged by the worker.
CREATE TABLE pending_domains (
  host TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  token_hash TEXT NOT NULL UNIQUE,
  expires_at INTEGER NOT NULL,
  created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);
