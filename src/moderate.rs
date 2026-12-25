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
/// Second brain: tiebreaker chat model consulted only when the first
/// reviewer is unsure (bare ID — the gateway takes no provider prefix).
/// `muse-ember-1.1`: chat-completions-native on OpenCode Go (operator
/// choice; the previous `glm-5.3` began returning HTTP 410s).
pub const SECOND_MODEL: &str = "muse-ember-1.1";
/// Third brain: final tiebreaker before the deterministic policy.
/// Cheap + fast flash model — only fires on double-unsure posts.
pub const THIRD_MODEL: &str = "deepseek-v4.1-flash";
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
const SESSION_ID: &str = "slugpost-moderation-v1";

/// Reviewer credentials + endpoint, cloned out of Config at boot.
#[derive(Clone)]
pub struct ReviewCfg {
    pub enabled: bool,
    pub api_key: String,
    pub model: String,
    pub base_url: String,
    pub site_url: String,
    /// Second-brain (tiebreaker for holds). Empty key = disabled.
    pub oc_api_key: String,
    pub oc_model: String,
    pub oc_third_model: String,
    pub oc_base_url: String,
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
            oc_api_key: c.opencode_api_key.clone(),
            oc_model: if c.opencode_model.trim().is_empty() {
                SECOND_MODEL.to_string()
            } else {
                c.opencode_model.trim().to_string()
            },
            oc_third_model: if c.opencode_third_model.trim().is_empty() {
                THIRD_MODEL.to_string()
            } else {
                c.opencode_third_model.trim().to_string()
            },
            oc_base_url: c.opencode_base_url.trim_end_matches('/').to_string(),
            db_path: c.db_path.clone(),
        }
    }

    fn second_enabled(&self) -> bool {
        self.enabled && !self.oc_api_key.is_empty()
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
    let confidence = v
        .get("confidence")
        .and_then(|c| c.as_f64())
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    if choice.is_empty() {
        return None;
    }
    Some((choice, confidence))
}

/// Second-brain prompt: same policies as the first reviewer's questions
/// (casino promos = delete, template SEO floods = hold) so both brains
/// judge by the same bar.
const SECOND_SYSTEM_PROMPT: &str = "You are the content moderator for SlugPost, a public publishing platform where anyone can publish instantly, including anonymous users. Review the submitted post and return a JSON verdict.\n\nPolicies — delete (auto-remove) when confident:\n1. gambling: online slots, togel/lottery, gacor/maxwin, deposit pulsa/QRIS, bookmaker links, casino reviews or bonus/promo pages with signup links, number predictions.\n2. spam: link farms, URL shortener layers, fake giveaways, phishing, fake bank/e-wallet login pages, malicious APKs.\n3. fraud: investment scams, illegal loans, account selling, crypto pumps, fake jobs asking for fees.\n4. csam: any sexual content involving minors — zero tolerance.\n5. drugs_weapons: sale, recipes, dealer contacts.\n6. malware: droppers, stealers, cracks/keygens with payloads.\nHold for human review (do NOT auto-delete): adult pornography, doxxing, hate speech, incitement to violence, mass copyright reuploads, template SEO floods, dangerous health/election hoaxes.\nApprove everything else, including opinions, criticism, marketing of legitimate businesses, and personal blogs.\n\nReturn ONLY this JSON object, no other text:\n{\"verdict\":\"approve\"|\"delete\"|\"hold\",\"category\":\"<one of the policy keys above, or other>\",\"confidence\":0.0-1.0,\"reason\":\"<one English sentence>\"}\nUse \"delete\" only when confidence >= 0.95 that the post violates a delete policy. When in doubt, \"hold\".";

pub struct SecondVerdict {
    pub verdict: String,
    pub category: String,
    pub confidence: f64,
    pub reason: String,
}

/// Parse the second brain's reply. Tolerates code fences and surrounding
/// prose; rejects unknown shapes (fail-closed: the post is held).
fn parse_second_verdict(text: &str) -> Option<SecondVerdict> {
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
    let confidence = v
        .get("confidence")
        .and_then(|c| c.as_f64())
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let category: String = v
        .get("category")
        .and_then(|c| c.as_str())
        .unwrap_or("other")
        .chars()
        .take(64)
        .collect();
    let reason: String = v
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or("")
        .chars()
        .take(500)
        .collect();
    Some(SecondVerdict {
        verdict,
        category,
        confidence,
        reason,
    })
}

fn second_prompt(p: &db::posts::PostRow) -> String {
    let body: String = p.content.chars().take(MAX_CONTENT_CHARS).collect();
    format!(
        "Title: {}\nFormat: {}\nAuthor: {}\nDomain: {}\nContent:\n{}",
        p.title,
        p.format,
        if p.author_id.is_some() {
            "registered user"
        } else {
            "anonymous"
        },
        if p.domain.is_empty() {
            "main site"
        } else {
            &p.domain
        },
        body
    )
}

async fn call_chat_brain(
    client: &reqwest::Client,
    rc: &ReviewCfg,
    model: &str,
    user_text: &str,
) -> Result<SecondVerdict, String> {
    let url = format!("{}/chat/completions", rc.oc_base_url);
    let text = client
        .post(&url)
        .bearer_auth(&rc.oc_api_key)
        .header("x-opencode-session", SESSION_ID)
        .json(&serde_json::json!({
            "model": model,
            "temperature": 0,
            // Verdicts are short, but this model thinks before answering —
            // the thinking shares the token budget, so keep headroom or the
            // final content arrives null (fail-closed: held for a human).
            "max_tokens": 1024,
            // Skip the chain-of-thought: a JSON verdict needs none.
            "reasoning_effort": "minimal",
            "messages": [
                {"role": "system", "content": SECOND_SYSTEM_PROMPT},
                {"role": "user", "content": user_text},
            ],
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !text.status().is_success() {
        return Err(format!("second brain HTTP {}", text.status().as_u16()));
    }
    let v: serde_json::Value = text.json().await.map_err(|e| e.to_string())?;
    let content = v
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "second brain returned no content".to_string())?;
    parse_second_verdict(&content).ok_or_else(|| "second brain unparseable".to_string())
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
    let answers = v
        .get("answers")
        .ok_or_else(|| "reviewer returned no answers".to_string())?;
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
    Ok(Decision {
        action,
        action_confidence,
        category,
        category_confidence,
    })
}

/// Outcome of one post's review (aggregated per tick for the log line).
#[derive(Default)]
struct PostOutcome {
    reviewed: bool,
    quarantined: bool,
    /// First-model failure: stop further chunks this tick (fail-soft).
    /// Second-brain/DB failures leave just that post pending.
    stop: bool,
    approve: u32,
    delete: u32,
    second_calls: u32,
}

/// Full pipeline for one post: fast decision model first; the second brain
/// (chat model) only when the first is unsure. Never fails hard — errors
/// leave the post pending for the next tick.
async fn review_post(
    pool: &db::Pool,
    client: &reqwest::Client,
    rc: &ReviewCfg,
    post: db::posts::PostRow,
) -> PostOutcome {
    let state = review_state(&post);
    let d = match call_decisions(client, rc, &state).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("moderation: model call failed: {e}");
            return PostOutcome {
                stop: true,
                ..Default::default()
            };
        }
    };
    if !["approve", "delete", "hold"].contains(&d.action.as_str()) {
        tracing::warn!(
            id = post.id.as_str(),
            "moderation: unknown action, left pending"
        );
        return PostOutcome {
            stop: true,
            ..Default::default()
        };
    }
    if d.action == "delete" && d.action_confidence >= QUARANTINE_CONFIDENCE {
        let (pid, cat, reason) = (post.id.clone(), d.category.clone(), d.reason());
        let pool3 = pool.clone();
        let ok = db::write(&pool3, move |c| {
            db::posts::set_verdict(c, &pid, "quarantined", &cat, &reason)
        })
        .await
        .unwrap_or(false);
        if ok {
            audit::log(
                &rc.db_path,
                "moderate_quarantine",
                &post.id,
                &d.category,
                "",
                &d.reason(),
            );
            return PostOutcome {
                reviewed: true,
                quarantined: true,
                delete: 1,
                ..Default::default()
            };
        }
        return PostOutcome::default();
    }
    if d.action == "approve" {
        let pool3 = pool.clone();
        let pid = post.id.clone();
        let ok = db::write(&pool3, move |c| {
            db::posts::set_verdict(c, &pid, "verified", "", "")
        })
        .await
        .unwrap_or(false);
        if ok {
            audit::log(
                &rc.db_path,
                "moderate_approve",
                &post.id,
                &d.category,
                "",
                &d.reason(),
            );
            return PostOutcome {
                reviewed: true,
                approve: 1,
                ..Default::default()
            };
        }
        return PostOutcome::default();
    }
    // Unsure (hold / low-confidence delete): second brain breaks the tie;
    // if it is off, down, or also unsure, the final policy auto-resolves
    // (zero manual review — see auto_quarantine).
    if !rc.second_enabled() {
        return auto_resolve(pool, rc, &post, &d.category, &d.reason()).await;
    }
    let prompt = second_prompt(&post);
    match call_chat_brain(client, rc, &rc.oc_model.clone(), &prompt).await {
        Ok(v) if v.verdict == "delete" && v.confidence >= QUARANTINE_CONFIDENCE => {
            let (pid, cat, reason) = (post.id.clone(), v.category.clone(), v.reason.clone());
            let pool3 = pool.clone();
            let ok = db::write(&pool3, move |c| {
                db::posts::set_verdict(c, &pid, "quarantined", &cat, &reason)
            })
            .await
            .unwrap_or(false);
            if ok {
                audit::log(
                    &rc.db_path,
                    "moderate_quarantine",
                    &post.id,
                    &v.category,
                    "2nd",
                    &v.reason,
                );
                return PostOutcome {
                    reviewed: true,
                    quarantined: true,
                    delete: 1,
                    second_calls: 1,
                    ..Default::default()
                };
            }
            PostOutcome::default()
        }
        Ok(v) if v.verdict == "approve" => {
            let pool3 = pool.clone();
            let pid = post.id.clone();
            let ok = db::write(&pool3, move |c| {
                db::posts::set_verdict(c, &pid, "verified", "", "")
            })
            .await
            .unwrap_or(false);
            if ok {
                audit::log(
                    &rc.db_path,
                    "moderate_approve",
                    &post.id,
                    &v.category,
                    "2nd",
                    &v.reason,
                );
                return PostOutcome {
                    reviewed: true,
                    approve: 1,
                    second_calls: 1,
                    ..Default::default()
                };
            }
            PostOutcome::default()
        }
        Ok(v) => {
            // Second brain also unsure: ask the third brain (flash model),
            // then the final policy decides on the latest label.
            match call_chat_brain(client, rc, &rc.oc_third_model.clone(), &prompt).await {
                Ok(t) if t.verdict == "delete" && t.confidence >= QUARANTINE_CONFIDENCE => {
                    let (pid, cat, reason) =
                        (post.id.clone(), t.category.clone(), t.reason.clone());
                    let pool3 = pool.clone();
                    let ok = db::write(&pool3, move |c| {
                        db::posts::set_verdict(c, &pid, "quarantined", &cat, &reason)
                    })
                    .await
                    .unwrap_or(false);
                    if ok {
                        audit::log(
                            &rc.db_path,
                            "moderate_quarantine",
                            &post.id,
                            &t.category,
                            "3rd",
                            &t.reason,
                        );
                        return PostOutcome {
                            reviewed: true,
                            quarantined: true,
                            delete: 1,
                            second_calls: 2,
                            ..Default::default()
                        };
                    }
                    PostOutcome::default()
                }
                Ok(t) if t.verdict == "approve" => {
                    let pool3 = pool.clone();
                    let pid = post.id.clone();
                    let ok = db::write(&pool3, move |c| {
                        db::posts::set_verdict(c, &pid, "verified", "", "")
                    })
                    .await
                    .unwrap_or(false);
                    if ok {
                        audit::log(
                            &rc.db_path,
                            "moderate_approve",
                            &post.id,
                            &t.category,
                            "3rd",
                            &t.reason,
                        );
                        return PostOutcome {
                            reviewed: true,
                            approve: 1,
                            second_calls: 2,
                            ..Default::default()
                        };
                    }
                    PostOutcome::default()
                }
                Ok(t) => {
                    let mut out = auto_resolve(pool, rc, &post, &t.category, &t.reason).await;
                    out.second_calls = 2;
                    if out.quarantined {
                        out.delete = 1;
                    }
                    out
                }
                Err(e) => {
                    tracing::warn!("moderation: third brain failed: {e}");
                    let mut out = auto_resolve(pool, rc, &post, &v.category, &v.reason).await;
                    out.second_calls = 2;
                    if out.quarantined {
                        out.delete = 1;
                    }
                    out
                }
            }
        }
        Err(e) => {
            // Second brain down: try the third brain, else the final policy
            // on the first model's label (never loop pending forever).
            tracing::warn!("moderation: second brain failed: {e}");
            match call_chat_brain(client, rc, &rc.oc_third_model.clone(), &prompt).await {
                Ok(t) if t.verdict == "delete" && t.confidence >= QUARANTINE_CONFIDENCE => {
                    let (pid, cat, reason) =
                        (post.id.clone(), t.category.clone(), t.reason.clone());
                    let pool3 = pool.clone();
                    let ok = db::write(&pool3, move |c| {
                        db::posts::set_verdict(c, &pid, "quarantined", &cat, &reason)
                    })
                    .await
                    .unwrap_or(false);
                    if ok {
                        audit::log(
                            &rc.db_path,
                            "moderate_quarantine",
                            &post.id,
                            &t.category,
                            "3rd",
                            &t.reason,
                        );
                        return PostOutcome {
                            reviewed: true,
                            quarantined: true,
                            delete: 1,
                            second_calls: 2,
                            ..Default::default()
                        };
                    }
                    PostOutcome::default()
                }
                Ok(t) if t.verdict == "approve" => {
                    let pool3 = pool.clone();
                    let pid = post.id.clone();
                    let ok = db::write(&pool3, move |c| {
                        db::posts::set_verdict(c, &pid, "verified", "", "")
                    })
                    .await
                    .unwrap_or(false);
                    if ok {
                        audit::log(
                            &rc.db_path,
                            "moderate_approve",
                            &post.id,
                            &t.category,
                            "3rd",
                            &t.reason,
                        );
                        return PostOutcome {
                            reviewed: true,
                            approve: 1,
                            second_calls: 2,
                            ..Default::default()
                        };
                    }
                    PostOutcome::default()
                }
                Ok(t) => {
                    let mut out = auto_resolve(pool, rc, &post, &t.category, &t.reason).await;
                    out.second_calls = 2;
                    if out.quarantined {
                        out.delete = 1;
                    }
                    out
                }
                Err(e2) => {
                    tracing::warn!("moderation: third brain failed: {e2}");
                    let mut out = auto_resolve(pool, rc, &post, &d.category, &d.reason()).await;
                    out.second_calls = 2;
                    if out.quarantined {
                        out.delete = 1;
                    }
                    out
                }
            }
        }
    }
}

/// Final policy ("third brain"): deterministic, no API call. Everything
/// the two models can't decide gets auto-resolved — zero manual review.
/// Violation labels quarantine (both brains saw violation signals, just
/// not confidently); anything else approves. Posts stay recoverable via
/// the admin queue, which now only audits history.
fn auto_quarantine(category: &str) -> bool {
    matches!(
        category,
        "gambling"
            | "spam"
            | "fraud"
            | "csam"
            | "drugs_weapons"
            | "malware"
            | "adult_or_abuse"
            | "template SEO floods"
            | "mass copyright reuploads"
    )
}

/// Auto-resolve an undecided post. Returns a PostOutcome with reviewed=true
/// unless the DB write itself failed (then it stays pending for next tick).
async fn auto_resolve(
    pool: &db::Pool,
    rc: &ReviewCfg,
    post: &db::posts::PostRow,
    category: &str,
    detail: &str,
) -> PostOutcome {
    let reason = format!("auto: {detail}");
    if auto_quarantine(category) {
        let (pid, cat, rsn) = (post.id.clone(), category.to_string(), reason.clone());
        let pool3 = pool.clone();
        let ok = db::write(&pool3, move |c| {
            db::posts::set_verdict(c, &pid, "quarantined", &cat, &rsn)
        })
        .await
        .unwrap_or(false);
        if ok {
            audit::log(
                &rc.db_path,
                "moderate_quarantine",
                &post.id,
                category,
                "auto",
                &reason,
            );
            return PostOutcome {
                reviewed: true,
                quarantined: true,
                delete: 1,
                ..Default::default()
            };
        }
        return PostOutcome::default();
    }
    let pool3 = pool.clone();
    let pid = post.id.clone();
    let rsn = reason.clone();
    let ok = db::write(&pool3, move |c| {
        db::posts::set_verdict(c, &pid, "verified", "", &rsn)
    })
    .await
    .unwrap_or(false);
    if ok {
        audit::log(
            &rc.db_path,
            "moderate_approve",
            &post.id,
            category,
            "auto",
            &reason,
        );
        return PostOutcome {
            reviewed: true,
            approve: 1,
            ..Default::default()
        };
    }
    PostOutcome::default()
}
/// One review pass over the oldest pending posts. Fast decision model
/// first, second brain only for unsure posts. Never fails hard — errors
/// are logged and retried next tick. Returns (reviewed, quarantined).
pub async fn review_once(pool: &db::Pool, rc: &ReviewCfg, limit: i64) -> (usize, usize) {
    if !rc.enabled {
        return (0, 0);
    }
    let pool2 = pool.clone();
    let rows = db::query(&pool2.read_conn().unwrap(), move |c| {
        db::posts::list_pending_moderation(c, limit)
    })
    .unwrap_or_default();
    if rows.is_empty() {
        return (0, 0);
    }
    // Custom UA: the gateways ask clients to identify as the product,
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
    let (mut n_approve, mut n_delete, mut n_second) = (0usize, 0usize, 0usize);
    // Parallel posts in small chunks: fills the 5s tick without hammering
    // the gateways. A failed first-model call stops further chunks this
    // tick (fail-soft: everything stays pending, retried next tick).
    let mut stop = false;
    for chunk in rows.chunks(MAX_CONCURRENT) {
        if stop {
            break;
        }
        let mut set = tokio::task::JoinSet::new();
        for p in chunk {
            let pool = pool.clone();
            let client = client.clone();
            let rc = rc.clone();
            let post = p.clone();
            set.spawn(async move { review_post(&pool, &client, &rc, post).await });
        }
        while let Some(r) = set.join_next().await {
            let Ok(out) = r else {
                continue;
            };
            if !out.reviewed {
                // First-model failure stops this tick (retry next tick).
                // Second-brain/DB failures leave just that post pending.
                if out.stop {
                    stop = true;
                }
                continue;
            }
            reviewed += 1;
            n_approve += out.approve as usize;
            n_delete += out.delete as usize;
            n_second += out.second_calls as usize;
            if out.quarantined {
                quarantined += 1;
            }
        }
    }
    if reviewed > 0 {
        tracing::info!(
            reviewed,
            quarantined,
            approve = n_approve,
            delete = n_delete,
            second = n_second,
            "moderation tick detail"
        );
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
    tracing::info!(
        model = rc.model.as_str(),
        second = rc.second_enabled(),
        "moderation worker started"
    );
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
            // Second brain off by default; second-brain tests opt in.
            oc_api_key: "".into(),
            oc_model: "test-model".into(),
            oc_third_model: "test-model-3".into(),
            oc_base_url: url.into(),
            db_path,
        }
    }

    fn cfg_second(url: &str) -> ReviewCfg {
        let mut rc = cfg_for(url);
        rc.oc_api_key = "test-key-2".into();
        rc
    }

    /// Minimal stub: accepts one POST, answers a canned Decisions body.
    fn fake_gateway(action: &str, action_conf: f64, category: &str, cat_conf: f64) -> String {
        fake_gateway_raw(&decisions_body(action, action_conf, category, cat_conf))
    }

    /// Minimal stub: serves each canned body to consecutive POSTs.
    fn serve_bodies(bodies: Vec<String>) -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        let ln = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", ln.local_addr().unwrap());
        std::thread::spawn(move || {
            for body in bodies {
                let Ok((mut s, _)) = ln.accept() else {
                    return;
                };
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).is_err() {
                        return;
                    }
                    let t = line.trim().to_lowercase();
                    if let Some(v) = t.strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    if t.is_empty() {
                        break;
                    }
                }
                let mut buf = vec![0u8; len];
                if r.read_exact(&mut buf).is_err() {
                    return;
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                if s.write_all(resp.as_bytes()).is_err() {
                    return;
                }
            }
        });
        url
    }

    /// Minimal stub: accepts one POST, answers a raw body as-is.
    fn fake_gateway_raw(body: &str) -> String {
        serve_bodies(vec![body.to_string()])
    }

    /// Paired stub: first POST gets the Decisions body, second the chat body.
    fn fake_pair(decisions_body: &str, chat_body: &str) -> String {
        serve_bodies(vec![decisions_body.to_string(), chat_body.to_string()])
    }

    fn decisions_body(action: &str, action_conf: f64, category: &str, cat_conf: f64) -> String {
        serde_json::json!({
            "model": "test-model",
            "answers": {
                "action": {"type": "choice", "choice": action, "confidence": action_conf, "probabilities": {action: action_conf}},
                "category": {"type": "choice", "choice": category, "confidence": cat_conf, "probabilities": {category: cat_conf}},
            },
            "usage": {"input_tokens": 10, "output_tokens": 0},
        })
        .to_string()
    }

    #[tokio::test]
    async fn third_brain_breaks_double_hold() {
        // span-02 hold, second hold, third approves → verified.
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "triple", "promo text");
        drop(conn);
        let chat = |verdict: &str| {
            serde_json::json!({"choices": [{"message": {"content": serde_json::to_string(&serde_json::json!({"verdict": verdict, "category": "other", "confidence": 0.9, "reason": "Fine."})).unwrap()}}]}).to_string()
        };
        let url = serve_bodies(vec![
            decisions_body("hold", 0.7, "other", 0.6),
            chat("hold"),
            chat("approve"),
        ]);
        let (n, q) = review_once(&pool, &cfg_second(&url), 10).await;
        assert_eq!((n, q), (1, 0));
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "triple", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            got.moderation_status, "verified",
            "third brain breaks the tie"
        );
    }

    #[test]
    fn second_verdict_parsing_matrix() {
        let v = parse_second_verdict(
            r#"{"verdict":"delete","category":"gambling","confidence":0.99,"reason":"Lottery."}"#,
        )
        .unwrap();
        assert_eq!(
            (v.verdict.as_str(), v.category.as_str()),
            ("delete", "gambling")
        );
        let v =
            parse_second_verdict("```json\n{\"verdict\":\" Approve \",\"confidence\":2.0}\n```")
                .unwrap();
        assert_eq!(v.verdict, "approve");
        assert_eq!(v.confidence, 1.0, "clamped");
        assert!(parse_second_verdict(r#"{"verdict":"nuke"}"#).is_none());
        assert!(parse_second_verdict("no json").is_none());
    }

    #[tokio::test]
    async fn second_brain_approves_hold() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "held-post", "some promo text");
        drop(conn);
        let chat = serde_json::json!({"choices": [{"message": {"content": "{\"verdict\":\"approve\",\"category\":\"other\",\"confidence\":0.9,\"reason\":\"Harmless.\"}"}}]}).to_string();
        let url = fake_pair(&decisions_body("hold", 0.8, "adult_or_abuse", 0.7), &chat);
        let (n, q) = review_once(&pool, &cfg_second(&url), 10).await;
        assert_eq!((n, q), (1, 0));
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "held-post", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            got.moderation_status, "verified",
            "second brain breaks the tie"
        );
    }

    #[tokio::test]
    async fn second_brain_deletes_hold() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "held-spam", "togel deposit pulsa");
        drop(conn);
        let chat = serde_json::json!({"choices": [{"message": {"content": "{\"verdict\":\"delete\",\"category\":\"gambling\",\"confidence\":0.99,\"reason\":\"Lottery links.\"}"}}]}).to_string();
        let url = fake_pair(&decisions_body("hold", 0.6, "gambling", 0.6), &chat);
        let (n, q) = review_once(&pool, &cfg_second(&url), 10).await;
        assert_eq!((n, q), (1, 1));
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "held-spam", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(got.moderation_status, "quarantined");
        assert_eq!(
            got.moderation_reason, "Lottery links.",
            "second brain writes the real sentence"
        );
    }

    #[tokio::test]
    async fn both_unsure_auto_resolves_by_label() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "unsure", "edgy satire post");
        drop(conn);
        let chat = serde_json::json!({"choices": [{"message": {"content": "{\"verdict\":\"hold\",\"category\":\"gambling\",\"confidence\":0.5,\"reason\":\"Needs human.\"}"}}]}).to_string();
        let url = fake_pair(&decisions_body("hold", 0.7, "gambling", 0.6), &chat);
        let (n, q) = review_once(&pool, &cfg_second(&url), 10).await;
        assert_eq!(
            (n, q),
            (1, 1),
            "violation label → quarantine, no human needed"
        );
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "unsure", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(got.moderation_status, "quarantined");
    }

    #[tokio::test]
    async fn second_brain_down_falls_back_to_policy() {
        // Stub serves only the Decisions answer; the second call fails
        // (connection refused) → final policy on the first label.
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "retry-me", "promo text");
        drop(conn);
        let url = fake_gateway("hold", 0.7, "other", 0.6);
        let (n, q) = review_once(&pool, &cfg_second(&url), 10).await;
        assert_eq!((n, q), (1, 0));
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "retry-me", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            got.moderation_status, "verified",
            "no violation signal → approve"
        );
    }

    #[test]
    fn choice_parsing_matrix() {
        let (c, p) = get_choice(
            &serde_json::json!({"type": "choice", "choice": " Delete ", "confidence": 0.99}),
        )
        .unwrap();
        assert_eq!(c, "delete");
        assert!((p - 0.99).abs() < 1e-9);
        // Confidence clamps; empty choice fails closed.
        let (_, p) =
            get_choice(&serde_json::json!({"choice": "approve", "confidence": 2.0})).unwrap();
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
        for key in [
            "approve",
            "delete",
            "hold",
            "gambling",
            "spam",
            "fraud",
            "csam",
            "drugs_weapons",
            "malware",
            "casino",
            "SEO",
        ] {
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
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "togel-gacor", "")
        })
        .unwrap()
        .unwrap();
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
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "clean-post", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(got.moderation_status, "verified");
        assert!(got.is_visible(9999999999));
    }

    #[test]
    fn auto_policy_mapping() {
        for cat in [
            "gambling",
            "spam",
            "fraud",
            "csam",
            "drugs_weapons",
            "malware",
            "adult_or_abuse",
            "template SEO floods",
            "mass copyright reuploads",
        ] {
            assert!(auto_quarantine(cat), "{cat} must quarantine");
        }
        for cat in ["other", "", "unknown"] {
            assert!(!auto_quarantine(cat), "{cat} must approve");
        }
    }

    #[tokio::test]
    async fn low_confidence_delete_auto_quarantines() {
        // Second brain off: violation label → final policy quarantines.
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "maybe-spam", "check this link");
        drop(conn);
        let url = fake_gateway("delete", 0.6, "spam", 0.55);
        let (n, q) = review_once(&pool, &cfg_for(&url), 10).await;
        assert_eq!((n, q), (1, 1));
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "maybe-spam", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(got.moderation_status, "quarantined");
        assert!(
            got.moderation_reason.starts_with("auto: "),
            "policy reason: {}",
            got.moderation_reason
        );
    }

    #[tokio::test]
    async fn unsure_other_auto_approves() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "borderline", "edgy satire post");
        drop(conn);
        let url = fake_gateway("hold", 0.7, "other", 0.6);
        let (n, q) = review_once(&pool, &cfg_for(&url), 10).await;
        assert_eq!((n, q), (1, 0));
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "borderline", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            got.moderation_status, "verified",
            "no violation signal → approve, zero manual review"
        );
    }
    #[tokio::test]
    async fn held_posts_are_not_rereviewed() {
        // Legacy held rows (pre-policy) stay out of the worker queue.
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "old-held", "check this link");
        db::posts::set_verdict(&conn, "01MODold-held", "held", "other", "auto: old").unwrap();
        drop(conn);
        let mut rc = cfg_for("http://127.0.0.1:1");
        rc.enabled = true;
        assert_eq!(review_once(&pool, &rc, 10).await, (0, 0));
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "old-held", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(got.moderation_status, "held");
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
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "untouched", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(got.moderation_status, "pending");
    }

    #[tokio::test]
    async fn unparseable_answer_stays_pending() {
        let (pool, conn) = db::testutil::test_pool();
        pending_post(&conn, "garbage", "hello");
        drop(conn);
        let url =
            fake_gateway_raw(r#"{"answers":{},"usage":{"input_tokens":1,"output_tokens":0}}"#);
        assert_eq!(review_once(&pool, &cfg_for(&url), 10).await, (0, 0));
        let p2 = pool.clone();
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "garbage", "")
        })
        .unwrap()
        .unwrap();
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
        let got = db::query(&p2.read_conn().unwrap(), |c| {
            db::posts::by_slug(c, "togel-2", "")
        })
        .unwrap()
        .unwrap();
        assert_eq!(got.moderation_label, "gambling");
        assert!(
            got.moderation_reason.contains("action=delete"),
            "reason derived: {}",
            got.moderation_reason
        );
    }
}
