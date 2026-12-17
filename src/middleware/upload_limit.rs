//! Per-user upload rate limiter (media writes only).
//!
//! Fixed per-minute windows keyed by account id, in-memory (single
//! instance like the rest). Cloneable handle stored in AppState so
//! each test app gets an isolated limiter — no global static.
//! `max_per_minute == 0` disables; admins bypass.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct Window {
    count: u32,
    reset: Instant,
}

#[derive(Clone, Default)]
pub struct UploadLimit {
    buckets: Arc<Mutex<HashMap<i64, Window>>>,
}

impl UploadLimit {
    pub fn new() -> Self {
        Self::default()
    }

    /// True when this upload may proceed (and records it when true or
    /// false — the window counts attempts, like middleware::ratelimit).
    pub fn allow(&self, user_id: i64, max_per_minute: u32, is_admin: bool) -> bool {
        if max_per_minute == 0 || is_admin {
            return true;
        }
        let mut m = self.buckets.lock().unwrap();
        let now = Instant::now();
        if m.len() > 10_000 {
            m.retain(|_, w| now < w.reset);
        }
        let w = m.entry(user_id).or_insert(Window { count: 0, reset: now + Duration::from_secs(60) });
        if now >= w.reset {
            *w = Window { count: 0, reset: now + Duration::from_secs(60) };
        }
        w.count += 1;
        w.count <= max_per_minute
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_per_user_and_admin_bypasses() {
        let rl = UploadLimit::new();
        assert!(rl.allow(1, 2, false));
        assert!(rl.allow(1, 2, false));
        assert!(!rl.allow(1, 2, false));
        assert!(rl.allow(2, 2, false));
        // Admin and unlimited never consume or block.
        for _ in 0..5 {
            assert!(rl.allow(1, 2, true));
            assert!(rl.allow(1, 0, false));
        }
        // A fresh limiter (new AppState in tests) starts clean.
        let fresh = UploadLimit::new();
        assert!(fresh.allow(1, 2, false));
    }
}
