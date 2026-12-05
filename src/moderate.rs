//! In-process AI moderation worker (post-moderation: publishing is instant,
//! the reviewer quarantines afterwards).
//!
//! Design (locked plan): same Rust process (no new binary, no new runtime),
//! direct SQLite access (no HTTP round-trip to our own API), OpenCode Go
//! gateway for verdicts only. Auto-quarantine fires only on `delete` with
//! confidence >= 0.95; everything else stays live until a human decides
//! in /admin/review. The worker never fails the boot and never blocks
//! request handlers — one task, 30s ticks, per-post timeout.
use std::sync::Arc;
use std::time::Duration;

use crate::{audit, config::Config, db};

/// Locked-in reviewer model (bare ID — the gateway takes no provider prefix).
pub const DEFAULT_MODEL: &str = "muse-spark-1.3-contributor";
/// Minimum confidence for auto-quarantine. Below this a `delete` verdict
/// is treated as `hold` (stays pending, human decides).
pub const QUARANTINE_CONFIDENCE: f64 = 0.95;
/// Posts reviewed per tick (cost bound: posts here are few, API is cheap).
const BATCH_LIMIT: i64 = 10;
const TICK_SECS: u64 = 30;
const REQUEST_TIMEOUT_SECS: u64 = 30;
/// Prompt cost guard: verdicts don't need the full body.
const MAX_CONTENT_CHARS: usize = 8000;

/// Stable routing session for the Go gateway: plain server-side calls
/// without it are rejected (MissingSessionID). One ID for the whole
/// worker is correct — it is a single logical conversation.
const SESSION_ID: &str = "slugpost-moderation-v1";

/// Reviewer credentials + endpoint, cloned out of Config at boot.
#[derive(Clone)]
pub struct ReviewCfg {
    pub enabled: bool,
    pub api_key: String,
    pub model: String,
    pub base_url: String,
    pub db_path: String,
}

impl ReviewCfg {
    pub fn from_cfg(c: &Config) -> Self {
        Self {
            enabled: c.reviewer_enabled(),
            api_key: c.opencode_api_key.clone(),
            model: if c.opencode_model.trim().is_empty() {
                DEFAULT_MODEL.to_string()
            } else {
                c.opencode_model.trim().to_string()
            },
            base_url: c.opencode_base_url.trim_end_matches('/').to_string(),
            db_path: c.db_path.clone(),
        }
    }
}

pub struct Verdict {
    pub verdict: String,
    pub category: String,
    pub confidence: f64,
    pub reason: String,
}

const SYSTEM_PROMPT: &str = "You are the content moderator for SlugPost, a public publishing platform where anyone can publish instantly, including anonymous users. Review the submitted post and return a JSON verdict.\n\nPolicies — delete (auto-remove) when confident:\n1. gambling: online slots, togel/lottery, gacor/maxwin, deposit pulsa/QRIS, bookmaker links, number predictions.\n2. spam: link farms, URL shortener layers, fake giveaways, phishing, fake bank/e-wallet login pages, malicious APKs.\n3. fraud: investment scams, illegal loans, account selling, crypto pumps, fake jobs asking for fees.\n4. csam: any sexual content involving minors — zero tolerance.\n5. drugs_weapons: sale, recipes, dealer contacts.\n6. malware: droppers, stealers, cracks/keygens with payloads.\nHold for human review (do NOT auto-delete): adult pornography, doxxing, hate speech, incitement to violence, mass copyright reuploads, SEO spam floods, dangerous health/election hoaxes.\nApprove everything else, including opinions, criticism, marketing of legitimate businesses, and personal blogs.\n\nReturn ONLY this JSON object, no other text:\n{\"verdict\":\"approve\"|\"delete\"|\"hold\",\"category\":\"<one of the policy keys above, or other>\",\"confidence\":0.0-1.0,\"reason\":\"<one English sentence>\"}\nUse \"delete\" only when confidence >= 0.95 that the post violates a delete policy. When in doubt, \"hold\".";

/// Parse a model reply into a verdict. Tolerates code fences and
/// surrounding prose; rejects unknown verdict shapes (fail-closed: the
/// caller leaves the post pending for a human).
pub fn parse_verdict(text: &str) -> Option<Verdict> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    let verdict = v.get("verdict")?.as_str()?.trim().to_lowercase();
    if !["approve", "delete", "hold"].contains(&verdict.as_str()) {
        return None;
    }
    let confidence = v.get("confidence").and_then(|c| c.as_f64()).unwrap_or(0.0).clamp(0.0, 1.0);
    let category: String = v
        .get("category")
        .and_then(|c| c.as_str())
        .unwrap_or("other")
        .chars()
        .take(64)
        .collect();
    let reason: String =
        v.get("reason").and_then(|r| r.as_str()).unwrap_or("").chars().take(500).collect();
    Some(Verdict { verdict, category, confidence, reason })
}

fn review_prompt(p: &db::posts::PostRow) -> String {
    let body: String = p.content.chars().take(MAX_CONTENT_CHARS).collect();
    format!(
        "Title: {}\nFormat: {}\nAuthor: {}\nDomain: {}\nContent:\n{}",
        p.title,
        p.format,
        if p.author_id.is_some() { "registered user" } else { "anonymous" },
        if p.domain.is_empty() { "main site" } else { &p.domain },
        body
    )
}

async fn call_model(client: &reqwest::Client, rc: &ReviewCfg, user_text: &str) -> Result<String, String> {
    let url = format!("{}/chat/completions", rc.base_url);
    let resp = client
        .post(&url)
        .bearer_auth(&rc.api_key)
        .header("x-opencode-session", SESSION_ID)
        .json(&serde_json::json!({
            "model": rc.model,
            "temperature": 0,
            // Verdicts are short, but this model thinks before answering —
            // the thinking shares the token budget, so keep headroom or the
            // final content arrives null (fail-closed: left pending).
            "max_tokens": 1024,
            // Skip the chain-of-thought: a JSON verdict needs none.
            "reasoning_effort": "minimal",
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT},
                {"role": "user", "content": user_text},
            ],
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("reviewer HTTP {}", resp.status().as_u16()));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    v.get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "reviewer returned no content".to_string())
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
    for p in &rows {
        let prompt = review_prompt(p);
        let text = match call_model(&client, rc, &prompt).await {
            Ok(t) => t,
            Err(e) => {
                // Network/gateway down: stop this batch, retry next tick
                // (per-post retry here would stall the worker N x timeout).
                tracing::warn!("moderation: model call failed: {e}");
                break;
            }
        };
        let Some(v) = parse_verdict(&text) else {
            tracing::warn!(id = p.id.as_str(), "moderation: unparseable verdict, left pending");
            continue;
        };
        reviewed += 1;
        let pool3 = pool.clone();
        if v.verdict == "delete" && v.confidence >= QUARANTINE_CONFIDENCE {
            let (id, cat, reason) = (p.id.clone(), v.category.clone(), v.reason.clone());
            let ok = db::blocking(&pool3, move |c| db::posts::set_verdict(c, &id, "quarantined", &cat, &reason))
                .await
                .unwrap_or(false);
            if ok {
                quarantined += 1;
                audit::log(&rc.db_path, "moderate_quarantine", &p.id, &v.category, "", &v.reason);
            }
        } else if v.verdict == "approve" {
            let id = p.id.clone();
            let ok = db::blocking(&pool3, move |c| db::posts::set_verdict(c, &id, "verified", "", ""))
                .await
                .unwrap_or(false);
            if ok {
                audit::log(&rc.db_path, "moderate_approve", &p.id, &v.category, "", &v.reason);
            }
        }
        // hold / low-confidence delete: stays pending for a human.
    }
    (reviewed, quarantined)
}

/// Worker loop: 30s ticks. Spawn once at boot; exits silently when the
/// key is missing so keyless dev stays quiet (one info line, not a crash).
pub async fn start(pool: db::Pool, cfg: Arc<Config>) {
    let rc = ReviewCfg::from_cfg(&cfg);
    if !rc.enabled {
        tracing::info!("moderation worker disabled (MODERATE_ENABLE=0 or OPENCODE_API empty)");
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
            db_path,
        }
    }

    /// Minimal stub: accepts one POST, answers a canned chat-completions body.
    fn fake_gateway(verdict_json: &str) -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        let ln = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", ln.local_addr().unwrap());
        // Real gateways return the verdict as a *string* inside content.
        let content = serde_json::to_string(verdict_json).unwrap();
        let body = format!("{{\"choices\":[{{\"message\":{{\"content\":{content}}}}}]}}");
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
    fn verdict_parsing_matrix() {
        let v = parse_verdict(r#"{"verdict":"delete","category":"gambling","confidence":0.99,"reason":"Online slot links."}"#).unwrap();
        assert_eq!((v.verdict.as_str(), v.category.as_str()), ("delete", "gambling"));
        assert!((v.confidence - 0.99).abs() < 1e-9);
        // Code fences + prose tolerated, verdict normalized.
        let v = parse_verdict("Sure:\n```json\n{\"verdict\":\" Approve \",\"category\":\"x\",\"confidence\":2.0,\"reason\":\"ok\"}\n```").unwrap();
        assert_eq!(v.verdict, "approve");
        assert_eq!(v.confidence, 1.0, "clamped");
        // Fail-closed: unknown verdict / no JSON / garbage.
        assert!(parse_verdict(r#"{"verdict":"nuke","confidence":1.0}"#).is_none());
        assert!(parse_verdict("no json here").is_none());
        assert!(parse_verdict("{\"verdict\":}").is_none());
    }

    #[test]
    fn prompt_names_policy_keys() {
        for key in ["gambling", "spam", "fraud", "csam", "drugs_weapons", "malware", "hold"] {
            assert!(SYSTEM_PROMPT.contains(key), "prompt must name {key}");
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
        let url = fake_gateway(r#"{"verdict":"delete","category":"gambling","confidence":0.99,"reason":"Lottery links."}"#);
        let (n, q) = review_once(&pool, &cfg_for(&url), 10).await;
        assert_eq!((n, q), (1, 1));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "togel-gacor", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_status, "quarantined");
        assert!(!got.is_visible(9999999999));
    }

    #[tokio::test]
    async fn approve_verifies_and_hold_stays_pending() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "clean-post", "my sourdough recipe");
        drop(conn);
        let url = fake_gateway(r#"{"verdict":"approve","category":"other","confidence":0.9,"reason":"Harmless recipe."}"#);
        let (n, q) = review_once(&pool, &cfg_for(&url), 10).await;
        assert_eq!((n, q), (1, 0));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "clean-post", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_status, "verified");
        assert!(got.is_visible(9999999999));
    }

    #[tokio::test]
    async fn low_confidence_delete_is_hold() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "maybe-spam", "check this link");
        drop(conn);
        let url = fake_gateway(r#"{"verdict":"delete","category":"spam","confidence":0.6,"reason":"Unsure."}"#);
        let (n, q) = review_once(&pool, &cfg_for(&url), 10).await;
        assert_eq!((n, q), (1, 0));
        let p2 = pool.clone();
        let got = db::blocking(&p2, |c| db::posts::by_slug(c, "maybe-spam", "")).await.unwrap().unwrap();
        assert_eq!(got.moderation_status, "pending", "stays for a human");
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
}
