//! Two-tier publish rate limiter (mirrors v2 `PublishRateLimiter`).
//!
//! Anonymous: 5 publishes/hour per IP. Authenticated: 50/hour per user.
//! Fixed hourly windows, in-memory (single instance like the rest).
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct Window {
    count: u32,
    reset: Instant,
}

struct Tier {
    max: u32,
    buckets: Mutex<HashMap<String, Window>>,
}

impl Tier {
    fn allow(&self, key: &str) -> bool {
        let mut m = self.buckets.lock().unwrap();
        let now = Instant::now();
        if m.len() > 10000 {
            m.retain(|_, w| now < w.reset);
        }
        let w = m.entry(key.to_string()).or_insert(Window { count: 0, reset: now + Duration::from_secs(3600) });
        if now >= w.reset {
            *w = Window { count: 0, reset: now + Duration::from_secs(3600) };
        }
        w.count += 1;
        w.count <= self.max
    }
}

/// Cloneable handle stored in AppState (per-state isolation keeps tests
/// independent — no global static).
#[derive(Clone)]
pub struct PublishLimit {
    anon: Arc<Tier>,
    auth: Arc<Tier>,
}

impl PublishLimit {
    pub fn new() -> Self {
        Self {
            anon: Arc::new(Tier { max: 5, buckets: Mutex::new(HashMap::new()) }),
            auth: Arc::new(Tier { max: 50, buckets: Mutex::new(HashMap::new()) }),
        }
    }

    /// True when the publish may proceed. `authed` selects the tier.
    pub fn allow(&self, authed: bool, key: &str) -> bool {
        if authed { self.auth.allow(key) } else { self.anon.allow(key) }
    }
}

impl Default for PublishLimit {
    fn default() -> Self {
        Self::new()
    }
}

pub const ANON_MSG: &str = "Too many publishes from this IP. Sign in to raise your limit, or try again in an hour.";
pub const AUTH_MSG: &str = "Too many publishes from your account. Please try again in an hour.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anon_caps_at_five_auth_at_fifty() {
        let rl = PublishLimit::new();
        for _ in 0..5 {
            assert!(rl.allow(false, "1.2.3.4"));
        }
        assert!(!rl.allow(false, "1.2.3.4"));
        assert!(rl.allow(false, "5.6.7.8"));
        for _ in 0..50 {
            assert!(rl.allow(true, "99"));
        }
        assert!(!rl.allow(true, "99"));
        assert!(rl.allow(true, "100"));
    }
}
