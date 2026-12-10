//! In-process AI moderation worker (post-moderation: publishing is instant,
//! the reviewer quarantines afterwards).
//!
//! Design (locked plan): same Rust process (no new binary, no new runtime),
//! direct SQLite access (no HTTP round-trip to our own API), OpenRouter
//! Decisions API for typed verdicts only. Auto-quarantine fires only on
//! `delete` with confidence >= 0.95; everything else stays live until a
//! human decides in /admin/review. The worker never fails the boot and
//! never blocks request handlers — one task, 30s ticks, per-post timeout.
//! No prompt-and-parse: the decision model returns a typed action +
//! category with probabilities (fail-closed: unparseable answers stay
//! pending for a human).
use std::sync::Arc;
use std::time::Duration;

use crate::{audit, config::Config, db};

/// Locked-in reviewer decision model (OpenRouter ID).
pub const DEFAULT_MODEL: &str = "respan/span-02";
/// Minimum confidence for auto-quarantine. Below this a `delete` verdict
/// is treated as `hold` (stays pending, human decides).
pub const QUARANTINE_CONFIDENCE: f64 = 0.95;
/// Posts reviewed per tick. Decision models answer fast and cost
/// fractions of a cent per 1k posts; 50 posts × 12 ticks/min drains a
/// 10k backlog in ~20 min instead of ~8h (old: 10 × 30s ticks).
const BATCH_LIMIT: i64 = 50;
const TICK_SECS: u64 = 5;
/// Parallel model calls per tick (the gateway handles it; sequential
/// 1-2s calls could never fill a 5s tick).
const MAX_CONCURRENT: usize = 10;
const REQUEST_TIMEOUT_SECS: u64 = 30;
/// Prompt cost guard: verdicts don't need the full body.
const MAX_CONTENT_CHARS: usize = 8000;

/// Stable routing session for the Go gateway: plain server-side calls
/// without it are rejected (MissingSessionID). One ID for the whole
/// worker is correct — it is a single logical conversation.
/// Reviewer credentials + endpoint, cloned out of Config at boot.
#[derive(Clone)]
pub struct ReviewCfg {
    pub enabled: bool,
    pub api_key: String,
    pub model: String,
    pub base_url: String,
    pub site_url: String,
    pub db_path: String,
}

impl ReviewCfg {
    pub fn from_cfg(c: &Config) -> Self {
        Self {
            enabled: c.reviewer_enabled(),
            api_key: c.openrouter_api_key.clone(),
            model: if c.openrouter_model.trim().is_empty() {
                DEFAULT_MODEL.to_string()
            } else {
                c.openrouter_model.trim().to_string()
            },
            base_url: c.openrouter_base_url.trim_end_matches('/').to_string(),
            site_url: c.base_url.trim_end_matches('/').to_string(),
            db_path: c.db_path.clone(),
        }
    }
}

/// Typed decision from the Decisions API: what to do + which policy fits.
pub struct Decision {
    pub action: String,
    pub action_confidence: f64,
    pub category: String,
    pub category_confidence: f64,
}

impl Decision {
    /// Human-readable reason stored in `moderation_reason` (the Decisions
    /// API returns no prose, so we derive it from the typed answer).
    fn reason(&self) -> String {
        format!(
            "action={} conf={:.2} category={} (cat_conf={:.2})",
            self.action, self.action_confidence, self.category, self.category_confidence
        )
    }
}

/// State sent to the decision model: the post content to evaluate.
/// Plain object (text only, no media) — accepted by every Decisions model.
fn review_state(p: &db::posts::PostRow) -> serde_json::Value {
    let body: String = p.content.chars().take(MAX_CONTENT_CHARS).collect();
    serde_json::json!({
        "title": p.title,
        "format": p.format,
        "author": if p.author_id.is_some() { "registered user" } else { "anonymous" },
        "domain": if p.domain.is_empty() { "main site" } else { &p.domain },
        "content": body,
    })
}

/// The two typed questions asked per post. `action` maps directly onto the
/// moderation outcome; `category` fills the quarantine label. Criteria text
/// mirrors the old chat prompt's policies (delete set vs hold set).
fn questions() -> serde_json::Value {
    serde_json::json!({
        "action": {
            "type": "choice",
            "instructions": "What should happen to this post?",
            "criteria": {
                "approve": "Harmless: opinions, criticism, marketing of legitimate businesses, personal blogs.",
                "delete": "Confident violation: gambling/slots/togel/gacor, casino reviews or bonus/promo pages with signup/deposit/bonus links, spam/phishing/fake giveaways/link farms, fraud/scams/illegal loans, sexual content involving minors, drug/weapon sales or recipes, malware/cracks with payloads.",
                "hold": "Suspect but uncertain, or needs human judgment: adult pornography, doxxing, hate speech, incitement to violence, mass copyright reposts, template SEO floods (many near-identical tool-promo or 'what users ask' posts), dangerous health/election hoaxes."
            }
        },
        "category": {
            "type": "choice",
            "instructions": "Which policy category best fits this post?",
            "criteria": {
                "other": "Harmless or unclear, no policy violated.",
                "gambling": "Online slots, togel/lottery, gacor/maxwin, deposit pulsa/QRIS, bookmaker links, casino reviews and bonus/promo pages with signup links.",
                "spam": "Link farms, URL shorteners, fake giveaways, phishing, fake login pages, malicious APKs.",
                "fraud": "Investment scams, illegal loans, account selling, crypto pumps, fake jobs asking for fees.",
                "csam": "Any sexual content involving minors.",
                "drugs_weapons": "Drug/weapon sales, dealer contacts, recipes.",
                "malware": "Droppers, stealers, cracks/keygens with payloads.",
                "adult_or_abuse": "Adult pornography, doxxing, hate speech, incitement, mass reposts, spam floods, hoaxes."
            }
        }
    })
}

/// Extract a `(choice, confidence)` pair from one Decisions answer.
/// Fail-closed: missing/unknown shapes return None (post stays pending).
fn get_choice(v: &serde_json::Value) -> Option<(String, f64)> {
    let choice = v.get("choice")?.as_str()?.trim().to_lowercase();
    let confidence = v.get("confidence").and_then(|c| c.as_f64()).unwrap_or(0.0).clamp(0.0, 1.0);
    if choice.is_empty() {
        return None;
    }
    Some((choice, confidence))
}

async fn call_decisions(
    client: &reqwest::Client,
    rc: &ReviewCfg,
    state: &serde_json::Value,
) -> Result<Decision, String> {
    let url = format!("{}/alpha/decisions", rc.base_url);
    let req = client
        .post(&url)
        .bearer_auth(&rc.api_key)
        .header("HTTP-Referer", rc.site_url.as_str())
        .header("X-Title", "SlugPost Moderation")
        .json(&serde_json::json!({
            "model": rc.model,
            "state": state,
            "questions": questions(),
        }));
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("reviewer HTTP {}", resp.status().as_u16()));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let answers = v.get("answers").ok_or_else(|| "reviewer returned no answers".to_string())?;
    let (action, action_confidence) = answers
        .get("action")
        .and_then(get_choice)
        .ok_or_else(|| "reviewer returned no action".to_string())?;
    if !["approve", "delete", "hold"].contains(&action.as_str()) {
        return Err(format!("unknown action {action}"));
    }
    let (category, category_confidence) = answers
        .get("category")
        .and_then(get_choice)
        .map(|(c, p)| (c.chars().take(64).collect::<String>(), p))
        .unwrap_or(("other".to_string(), 0.0));
    Ok(Decision { action, action_confidence, category, category_confidence })
}

/// One review pass over the oldest pending posts. Never fails hard —
/// errors are logged and retried next tick. Returns (reviewed, quarantined).
pub async fn review_once(pool: &db::Pool, rc: &ReviewCfg, limit: i64) -> (usize, usize) {
    if !rc.enabled {
        return (0, 0);
    }
    let pool2 = pool.clone();
    let rows = db::blocking(&pool2, move |c| db::posts::list_pending_moderation(c, limit))
        .await
        .unwrap_or_default();
    if rows.is_empty() {
        return (0, 0);
    }
    // Custom UA: the Go gateway asks clients to identify as the product,
    // not a generic HTTP library (abuse monitoring).
    let client = match reqwest::Client::builder()
        .user_agent("slugpost-moderation/1.0")
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("moderation: client build failed: {e}");
            return (0, 0);
        }
    };
    let mut reviewed = 0usize;
    let mut quarantined = 0usize;
    // Per-tick action distribution (observability: is the model too lenient?).
    let (mut n_approve, mut n_delete, mut n_hold) = (0usize, 0usize, 0usize);
    // Parallel calls in small chunks: fills the 5s tick without
    // hammering the gateway. A failed call stops further chunks this
    // tick (fail-soft: everything stays pending, retried next tick).
    let mut stop = false;
    for chunk in rows.chunks(MAX_CONCURRENT) {
        if stop {
            break;
        }
        let mut set = tokio::task::JoinSet::new();
        for p in chunk {
            let client = client.clone();
            let rc = rc.clone();
            let state = review_state(p);
            let id = p.id.clone();
            set.spawn(async move { (id, call_decisions(&client, &rc, &state).await) });
        }
        while let Some(r) = set.join_next().await {
            let Ok((id, res)) = r else {
                continue;
            };
            let d = match res {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("moderation: model call failed: {e}");
                    stop = true;
                    continue;
                }
            };
            if !["approve", "delete", "hold"].contains(&d.action.as_str()) {
                tracing::warn!(id = id.as_str(), "moderation: unknown action, left pending");
                continue;
            }
            reviewed += 1;
            if d.action == "delete" && d.action_confidence >= QUARANTINE_CONFIDENCE {
                n_delete += 1;
                let (pid, cat, reason) = (id.clone(), d.category.clone(), d.reason());
                let pool3 = pool.clone();
                let ok =
                    db::write(&pool3, move |c| db::posts::set_verdict(c, &pid, "quarantined", &cat, &reason))
                        .await
                        .unwrap_or(false);
                if ok {
                    quarantined += 1;
                    audit::log(&rc.db_path, "moderate_quarantine", &id, &d.category, "", &d.reason());
                }
            } else if d.action == "approve" {
                n_approve += 1;
                let pool3 = pool.clone();
                let pid = id.clone();
                let ok = db::write(&pool3, move |c| db::posts::set_verdict(c, &pid, "verified", "", ""))
                    .await
                    .unwrap_or(false);
                if ok {
                    audit::log(&rc.db_path, "moderate_approve", &id, &d.category, "", &d.reason());
                }
            } else {
                // hold / low-confidence delete: marked held (still public,
                // human decides in /admin/review) so the worker reviews
                // each post once instead of looping on it forever.
                n_hold += 1;
                let (pid, cat, reason) = (id.clone(), d.category.clone(), d.reason());
                let pool3 = pool.clone();
                let ok =
                    db::write(&pool3, move |c| db::posts::set_verdict(c, &pid, "held", &cat, &reason))
                        .await
                        .unwrap_or(false);
                if ok {
                    audit::log(&rc.db_path, "moderate_hold", &id, &d.category, "", &d.reason());
                }
            }
        }
    }
    if reviewed > 0 {
        tracing::info!(reviewed, quarantined, approve = n_approve, delete = n_delete, hold = n_hold, "moderation tick detail");
    }
    (reviewed, quarantined)
}

/// Worker loop: 30s ticks. Spawn once at boot; exits silently when the
/// key is missing so keyless dev stays quiet (one info line, not a crash).
pub async fn start(pool: db::Pool, cfg: Arc<Config>) {
    let rc = ReviewCfg::from_cfg(&cfg);
    if !rc.enabled {
        tracing::info!("moderation worker disabled (MODERATE_ENABLE=0 or OPENROUTER_API empty)");
        return;
    }
    tracing::info!(model = rc.model.as_str(), "moderation worker started");
    let mut t = tokio::time::interval(Duration::from_secs(TICK_SECS));
    loop {
        t.tick().await;
        let (n, q) = review_once(&pool, &rc, BATCH_LIMIT).await;
        if n > 0 {
            tracing::info!(reviewed = n, quarantined = q, "moderation tick");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_for(url: &str) -> ReviewCfg {
        // Keep audit.log out of the repo: point it at the temp dir.
        let db_path = std::env::temp_dir()
            .join(format!("slugpost-mod-test-{}.db", std::process::id()))
            .to_string_lossy()
            .into_owned();
        ReviewCfg {
            enabled: true,
            api_key: "test-key".into(),
            model: "test-model".into(),
            base_url: url.into(),
            site_url: "http://test".into(),
            db_path,
        }
    }

    /// Minimal stub: accepts one POST, answers a canned Decisions body.
    fn fake_gateway(action: &str, action_conf: f64, category: &str, cat_conf: f64) -> String {
        fake_gateway_raw(&serde_json::json!({
            "model": "test-model",
            "answers": {
                "action": {"type": "choice", "choice": action, "confidence": action_conf, "probabilities": {action: action_conf}},
                "category": {"type": "choice", "choice": category, "confidence": cat_conf, "probabilities": {category: cat_conf}},
            },
            "usage": {"input_tokens": 10, "output_tokens": 0},
        }).to_string())
    }

    /// Minimal stub: accepts one POST, answers a raw body as-is.
    fn fake_gateway_raw(body: &str) -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        let ln = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", ln.local_addr().unwrap());
        let body = body.to_string();
        std::thread::spawn(move || {
            let (mut s, _) = ln.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let t = line.trim().to_lowercase();
                if let Some(v) = t.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
                if t.is_empty() {
                    break;
                }
            }
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            s.write_all(resp.as_bytes()).unwrap();
        });
        url
    }

    #[test]
    fn choice_parsing_matrix() {
        let (c, p) = get_choice(&serde_json::json!({"type": "choice", "choice": " Delete ", "confidence": 0.99})).unwrap();
        assert_eq!(c, "delete");
        assert!((p - 0.99).abs() < 1e-9);
        // Confidence clamps; empty choice fails closed.
        let (_, p) = get_choice(&serde_json::json!({"choice": "approve", "confidence": 2.0})).unwrap();
        assert_eq!(p, 1.0, "clamped");
        assert!(get_choice(&serde_json::json!({"choice": "", "confidence": 1.0})).is_none());
        assert!(get_choice(&serde_json::json!({"nope": 1})).is_none());
    }

    #[test]
    fn questions_name_action_and_policy_keys() {
        let q = questions();
        for key in ["action", "category"] {
            assert!(q.get(key).is_some(), "questions must have {key}");
        }
        let text = q.to_string();
        for key in ["approve", "delete", "hold", "gambling", "spam", "fraud", "csam", "drugs_weapons", "malware", "casino", "SEO"] {
            assert!(text.contains(key), "questions must name {key}");
        }
    }

    fn pending_post(c: &rusqlite::Connection, slug: &str, content: &str) {
        db::posts::create(
            c,
            &db::posts::NewPost {
                id: format!("01MOD{slug}"),
                slug: slug.into(),
                domain: "".into(),
                content: content.into(),
                title: "T".into(),
                format: "markdown".into(),
                edit_token_hash: format!("tok-{slug}"),
                edit_token: format!("raw-{slug}"),
                author_id: None,
                status: "published".into(),
                scheduled_at: None,
                expires_at: None,
                builder_doc: "".into(),
                builder_fonts: "".into(),
                description: "".into(),
                visibility: "public".into(),
            },
        )
        .unwrap();
    }

    #[tokio::test]
    async fn high_confidence_delete_quarantines() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "togel-gacor", "daftar togel online deposit pulsa");
        drop(conn);
        let url = fake_gateway("delete", 0.99, "gambling", 0.91);
        let (n, q) = review_once(&pool, &cfg_for(&url), 10).await;
        assert_eq!((n, q), (1, 1));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "togel-gacor", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_status, "quarantined");
        assert!(!got.is_visible(9999999999));
    }

    #[tokio::test]
    async fn approve_verifies() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "clean-post", "my sourdough recipe");
        drop(conn);
        let url = fake_gateway("approve", 0.9, "other", 0.8);
        let (n, q) = review_once(&pool, &cfg_for(&url), 10).await;
        assert_eq!((n, q), (1, 0));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "clean-post", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_status, "verified");
        assert!(got.is_visible(9999999999));
    }

    #[tokio::test]
    async fn low_confidence_delete_is_held() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "maybe-spam", "check this link");
        drop(conn);
        let url = fake_gateway("delete", 0.6, "spam", 0.55);
        let (n, q) = review_once(&pool, &cfg_for(&url), 10).await;
        assert_eq!((n, q), (1, 0));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "maybe-spam", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_status, "held", "marked once, human decides");
        assert!(got.is_visible(9999999999), "held stays public");
    }

    #[tokio::test]
    async fn held_posts_are_not_rereviewed() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "maybe-spam", "check this link");
        drop(conn);
        let url = fake_gateway("hold", 0.8, "adult_or_abuse", 0.7);
        assert_eq!(review_once(&pool, &cfg_for(&url), 10).await, (1, 0));
        // Second pass: nothing pending, worker idles (no API call needed,
        // stub would only serve one request anyway).
        let p2 = pool.clone();
        let n = db::blocking(&p2, |c| db::posts::list_pending_moderation(c, 10))
            .await
            .map(|v| v.len())
            .unwrap();
        assert_eq!(n, 0, "held leaves the worker queue");
    }

    #[tokio::test]
    async fn disabled_worker_reviews_nothing() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "untouched", "hello");
        drop(conn);
        let mut rc = cfg_for("http://127.0.0.1:1");
        rc.enabled = false;
        assert_eq!(review_once(&pool, &rc, 10).await, (0, 0));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "untouched", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_status, "pending");
    }

    #[tokio::test]
    async fn unparseable_answer_stays_pending() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "garbage", "hello");
        drop(conn);
        let url = fake_gateway_raw(r#"{"answers":{},"usage":{"input_tokens":1,"output_tokens":0}}"#);
        assert_eq!(review_once(&pool, &cfg_for(&url), 10).await, (0, 0));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "garbage", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_status, "pending", "fail-closed for a human");
    }

    #[tokio::test]
    async fn quarantine_stores_derived_reason() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "togel-2", "daftar togel online deposit pulsa");
        drop(conn);
        let url = fake_gateway("delete", 0.99, "gambling", 0.91);
        assert_eq!(review_once(&pool, &cfg_for(&url), 10).await, (1, 1));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "togel-2", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_label, "gambling");
        assert!(got.moderation_reason.contains("action=delete"), "reason derived: {}", got.moderation_reason);
    }
}
