use std::{
    future::Future,
    pin::Pin,
    sync::{Mutex, OnceLock},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use futures_core::Stream;
use futures_util::StreamExt;
use ntex::http::{header, StatusCode};
use ntex::web::{self, HttpRequest, HttpResponse};

use super::{html, Ctx, WorkerState};
use crate::{db, templates};

/// AI providers + SSE rewrite (port of v2 handlers/ai.go + services/ai.go).
/// Providers speak OpenAI-compatible /chat/completions or Anthropic
/// /messages; the backend proxies + normalizes both into
/// `data: {"delta":"…"}` events ending with `data: [DONE]`.
pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(web::resource("/setting/ai").route(web::get().to_with_state(ai_page)));
    cfg.service(
        web::resource("/api/ai/providers")
            .route(web::get().to_with_state(list_providers))
            .route(web::post().to_with_state(create_provider)),
    );
    cfg.service(
        web::resource("/api/ai/providers/{id}")
            .route(web::put().to_with_state(update_provider))
            .route(web::delete().to_with_state(delete_provider)),
    );
    cfg.service(
        web::resource("/api/ai/providers/{id}/default")
            .route(web::post().to_with_state(set_default)),
    );
    cfg.service(web::resource("/api/ai/rewrite").route(web::post().to_with_state(rewrite)));
    cfg.service(web::resource("/api/ai-images").route(web::post().to_with_state(ai_images)));
    cfg.service(web::resource("/api/ai/llm/models").route(web::get().to_with_state(llm_models)));
    cfg.service(
        web::resource("/api/ai/llm/chat/completions")
            .route(web::post().to_with_state(llm_chat_completions)),
    );
}

fn json_err(status: StatusCode, msg: &str) -> HttpResponse {
    HttpResponse::Ok()
        .status(status)
        .content_type("application/json")
        .body(format!("{{\"success\":false,\"error\":\"{msg}\"}}"))
}

fn json_ok(v: serde_json::Value) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("application/json")
        .body(v.to_string())
}

fn uid(ctx: &Ctx) -> Result<i64, HttpResponse> {
    ctx.user
        .as_ref()
        .map(|u| u.id)
        .ok_or_else(|| json_err(StatusCode::UNAUTHORIZED, "authentication required"))
}

fn masked(raw: &str) -> String {
    if raw.len() > 8 {
        format!("{}…{}", &raw[..4], &raw[raw.len() - 4..])
    } else {
        "…".to_string()
    }
}

fn models_of(row: &db::ai::ProviderRow) -> Vec<String> {
    serde_json::from_str(&row.models_json).unwrap_or_default()
}

fn view_of(row: &db::ai::ProviderRow) -> serde_json::Value {
    serde_json::json!({
        "id": row.id, "name": row.name, "driver": row.driver,
        "base_url": row.base_url, "api_key": masked(&row.api_key),
        "models": models_of(row), "default_model": row.default_model,
        "is_default": row.is_default, "max_tokens": row.max_tokens,
    })
}

/// Like view_of, but with the live OpenRouter free-model list merged in
/// (see effective_models): editor dropdowns stay current as OpenRouter
/// rotates its free catalog, with no manual re-saving of the provider.
fn view_of_live(row: &db::ai::ProviderRow, live_free: &[String]) -> serde_json::Value {
    let (models, default_model) = effective_models(row, live_free);
    serde_json::json!({
        "id": row.id, "name": row.name, "driver": row.driver,
        "base_url": row.base_url, "api_key": masked(&row.api_key),
        "models": models, "default_model": default_model,
        "is_default": row.is_default, "max_tokens": row.max_tokens,
    })
}

// --- provider CRUD (mirror v2 /api/ai/providers*) ---

async fn list_providers(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let _pool = s.pool.clone();
    let rows = s
        .read(move |c| db::ai::list_by_user(c, user_id))
        .unwrap_or_default();
    let live = live_free_models(&rows).await;
    let out: Vec<_> = rows.iter().map(|r| view_of_live(r, &live)).collect();
    json_ok(serde_json::json!({"providers": out}))
}

#[derive(serde::Deserialize, Default)]
struct ProviderBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    driver: String,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    default_model: String,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    max_tokens: i64,
}

fn validate_body(b: &ProviderBody, need_key: bool) -> Result<String, (StatusCode, String)> {
    let err = |m: &str| (StatusCode::BAD_REQUEST, m.to_string());
    if b.name.trim().is_empty() || b.base_url.trim().is_empty() {
        return Err(err("name and base URL are required"));
    }
    if b.driver != "openai" && b.driver != "anthropic" {
        return Err(err("driver must be openai or anthropic"));
    }
    if need_key && b.api_key.trim().is_empty() {
        return Err(err("API key is required"));
    }
    Ok(b.base_url.trim().trim_end_matches('/').to_string())
}

async fn create_provider(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<ProviderBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let base = match validate_body(&b, true) {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m),
    };
    let id = new_ulid();
    let models_json = serde_json::to_string(&b.models).unwrap_or_else(|_| "[]".into());
    let pool = s.pool.clone();
    let (iid, iname, idriver, ibase, ikey, imodels, idef, idefault, itok) = (
        id.clone(),
        b.name.trim().to_string(),
        b.driver.clone(),
        base.clone(),
        b.api_key.trim().to_string(),
        models_json.clone(),
        b.default_model.clone(),
        b.is_default,
        b.max_tokens,
    );
    let created = db::write(&pool, move |c| {
        db::ai::create(
            c, &iid, user_id, &iname, &idriver, &ibase, &ikey, &imodels, &idef, idefault, itok,
        )
    })
    .await
    .is_ok();
    // re-read for the view (cheap, single row)
    let _pool = s.pool.clone();
    let full = s
        .read(move |c| db::ai::get(c, &id, user_id))
        .unwrap_or(None);
    match (created, full) {
        (true, Some(r)) => HttpResponse::Ok()
            .status(StatusCode::CREATED)
            .content_type("application/json")
            .body(serde_json::json!({"success": true, "provider": view_of(&r)}).to_string()),
        _ => json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to add provider"),
    }
}

async fn update_provider(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<String>,
    b: web::types::Json<ProviderBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let base = match validate_body(&b, false) {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m),
    };
    // "********" = unchanged, "" = clear, anything else = replace.
    let key: Option<String> = match b.api_key.as_str() {
        "********" => None,
        "" => Some(String::new()),
        k => Some(k.trim().to_string()),
    };
    let models_json = serde_json::to_string(&b.models).unwrap_or_else(|_| "[]".into());
    let pool = s.pool.clone();
    let iid = id.clone();
    let ok = db::write(&pool, move |c| {
        db::ai::update(
            c,
            &iid,
            user_id,
            b.name.trim(),
            &b.driver,
            &base,
            key.as_deref(),
            &models_json,
            &b.default_model,
            b.is_default,
            b.max_tokens,
        )
    })
    .await
    .unwrap_or(false);
    if !ok {
        return json_err(StatusCode::NOT_FOUND, "provider not found");
    }
    let _pool = s.pool.clone();
    match s
        .read(move |c| db::ai::get(c, &id, user_id))
        .unwrap_or(None)
    {
        Some(r) => json_ok(serde_json::json!({"success": true, "provider": view_of(&r)})),
        None => json_err(StatusCode::NOT_FOUND, "provider not found"),
    }
}

async fn delete_provider(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let pool = s.pool.clone();
    let iid = id.clone();
    let res = db::write(&pool, move |c| db::ai::delete_owned(c, &iid, user_id))
        .await
        .unwrap_or((false, false));
    let (gone, was_default) = res;
    if !gone {
        return json_err(StatusCode::NOT_FOUND, "provider not found");
    }
    if was_default {
        // Promote the first remaining provider (v2 behavior).
        let pool = s.pool.clone();
        let _ = db::write(&pool, move |c| {
            let rest = db::ai::list_by_user(c, user_id)?;
            if let Some(first) = rest.first() {
                let fid = first.id.clone();
                db::ai::set_default(c, &fid, user_id)?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .await;
    }
    HttpResponse::Ok()
        .status(StatusCode::NO_CONTENT)
        .body(ntex::util::Bytes::new())
}

async fn set_default(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let pool = s.pool.clone();
    match db::write(&pool, move |c| db::ai::set_default(c, &id, user_id)).await {
        Ok(true) => json_ok(serde_json::json!({"ok": true})),
        _ => json_err(StatusCode::NOT_FOUND, "provider not found"),
    }
}

fn new_ulid() -> String {
    use rand::RngCore;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    let rand = u128::from_be_bytes(b) & ((1u128 << 80) - 1);
    ulid::Ulid::from_parts(now_ms, rand).to_string()
}

// --- SSE rewrite proxy ---

fn mode_instruction(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "improve" => "Improve the following text: tighten phrasing, fix awkward wording, enhance clarity and flow, preserve the original meaning and tone. Return only the improved text, no preamble or explanation.",
        "rewrite" => "Rewrite the following text in a fresh way while preserving the original meaning. Vary sentence structure and word choice. Return only the rewritten text, no preamble or explanation.",
        "shorten" => "Shorten the following text while preserving its key points and meaning. Be concise but complete. Return only the shortened text, no preamble or explanation.",
        "expand" => "Expand the following text with additional detail, examples, and elaboration while staying on topic. Return only the expanded text, no preamble or explanation.",
        "fix" => "Fix grammar, spelling, and punctuation in the following text. Do not change the wording or meaning beyond what is necessary for correctness. Return only the corrected text, no preamble or explanation.",
        _ => return None,
    })
}

#[derive(serde::Deserialize, Default)]
struct RewriteBody {
    #[serde(default)]
    provider_id: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    instruction: String,
    #[serde(default)]
    content_type: String,
    /// "create" (/publish, from scratch) or "edit" (default; editors).
    /// Only create earns the HTML craft block server-side.
    #[serde(default)]
    intent: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Driver {
    OpenAI,
    Anthropic,
}

struct Upstream {
    url: String,
    headers: Vec<(String, String)>,
    body: String,
    driver: Driver,
    provider_name: String,
}

/// Headers every upstream gets. OpenCode Go rejects requests without a
/// stable `x-opencode-session` (400 MissingSessionID) and asks clients to
/// identify themselves instead of sending a generic HTTP-library UA, so
/// both ride along on opencode.ai upstreams (harmless elsewhere: the UA
/// is sent for all drivers, the session header only to OpenCode).
fn extra_headers(base: &str) -> Vec<(String, String)> {
    let mut h = vec![("User-Agent".into(), "slugpost-ai/1.0".into())];
    if base.contains("opencode.ai") {
        h.push(("x-opencode-session".into(), "slugpost-ai-rewrite-v1".into()));
    }
    h
}

fn build_upstream(p: &db::ai::ProviderRow, model: &str, instruction: &str, text: &str) -> Upstream {
    let base = p.base_url.trim_end_matches('/').to_string();
    let mut extra = extra_headers(&base);
    if p.driver == "anthropic" {
        // Anthropic requires max_tokens; keep the generous default.
        let max_tokens = if p.max_tokens > 0 {
            p.max_tokens
        } else {
            65536
        };
        let body = serde_json::json!({
            "model": model, "max_tokens": max_tokens, "stream": true,
            "system": instruction, "messages": [{"role": "user", "content": text}],
        });
        // Dual auth on purpose: api.anthropic.com accepts either header,
        // while Anthropic-format shims (MiniMax, DeepSeek, OpenCode) tend
        // to check x-api-key. anthropic-version tracks the current SDK.
        let mut headers = vec![
            ("x-api-key".into(), p.api_key.clone()),
            ("Authorization".into(), format!("Bearer {}", p.api_key)),
            ("anthropic-version".into(), "2026-10-21".into()),
        ];
        headers.append(&mut extra);
        Upstream {
            url: format!("{base}/messages"),
            headers,
            body: body.to_string(),
            driver: Driver::Anthropic,
            provider_name: p.name.clone(),
        }
    } else {
        // `max_tokens` is deprecated in favor of `max_completion_tokens`
        // and rejected outright by GPT-5+/reasoning models. Compat
        // endpoints also differ on the old name, so send a cap only when
        // the user set one explicitly (via the modern name); otherwise
        // omit it and let the provider default apply.
        let mut body = serde_json::json!({
            "model": model, "stream": true,
            "messages": [{"role": "system", "content": instruction}, {"role": "user", "content": text}],
        });
        if p.max_tokens > 0 {
            body["max_completion_tokens"] = serde_json::json!(p.max_tokens);
        }
        let mut headers = vec![("Authorization".into(), format!("Bearer {}", p.api_key))];
        headers.append(&mut extra);
        Upstream {
            url: format!("{base}/chat/completions"),
            headers,
            body: body.to_string(),
            driver: Driver::OpenAI,
            provider_name: p.name.clone(),
        }
    }
}

// --- builder AI proxy (OpenAI-compatible) ---
//
// The vendored builder agent speaks OpenAI chat-completions (non-streaming
// with tool calls). With serverKeys enabled it calls this proxy instead
// of the provider APIs directly: we resolve the `<provider_id>/<model>`
// prefix to one of the user's stored OpenAI-driver providers and forward
// the request with that provider's key, which never leaves the server.
// Anthropic-driver providers are excluded here (the builder always
// speaks OpenAI format to this proxy); Claude remains available via
// OpenCode Console/OpenRouter providers in OpenAI format.

fn llm_err(status: StatusCode, msg: &str) -> HttpResponse {
    HttpResponse::Ok()
        .status(status)
        .content_type("application/json")
        .body(
            serde_json::json!({"error": {"message": msg, "type": "invalid_request_error"}})
                .to_string(),
        )
}

/// GPT-5+ / o-series reject `max_tokens`; they want `max_completion_tokens`.
fn modern_openai_model(m: &str) -> bool {
    if let Some(rest) = m.strip_prefix("gpt-") {
        return rest
            .chars()
            .next()
            .is_some_and(|c| ('5'..='9').contains(&c));
    }
    m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") || m.starts_with("chatgpt-")
}

/// Rename `max_tokens` to `max_completion_tokens` for modern OpenAI
/// models (compat endpoints keep accepting the old name as-is).
fn llm_token_param(body: &mut serde_json::Value, upstream_model: &str) {
    if !modern_openai_model(upstream_model) {
        return;
    }
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    if obj.contains_key("max_completion_tokens") {
        obj.remove("max_tokens");
    } else if let Some(v) = obj.remove("max_tokens") {
        obj.insert("max_completion_tokens".into(), v);
    }
}

/// Provider ids are ULIDs (26 chars, Crockford base32 — no I, L, O, U).
fn is_ulid_like(s: &str) -> bool {
    s.len() == 26
        && s.bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'H' | b'J' | b'K' | b'M' | b'N' | b'P'..=b'T' | b'V'..=b'Z'))
}

/// `<provider_id>/<model>` → (row index, upstream model). Falls back to
/// the user's default OpenAI-driver provider with the model unchanged.
fn resolve_llm_model(rows: &[db::ai::ProviderRow], model_field: &str) -> Option<(usize, String)> {
    if let Some((pid, rest)) = model_field.split_once('/') {
        if let Some((i, _)) = rows
            .iter()
            .enumerate()
            .find(|(_, r)| r.id == pid && r.driver == "openai")
        {
            return Some((i, rest.to_string()));
        }
    }
    let i = rows
        .iter()
        .position(|r| r.driver == "openai" && r.is_default)
        .or_else(|| rows.iter().position(|r| r.driver == "openai"))?;
    let models: Vec<String> = serde_json::from_str(&rows[i].models_json).unwrap_or_default();
    // Empty selection (e.g. the builder sends before model discovery
    // finished): the provider's default, else its first model. Forwarding
    // "" upstream only earns a 400 "Model is unavailable".
    if model_field.is_empty() {
        if !rows[i].default_model.is_empty() {
            return Some((i, rows[i].default_model.clone()));
        }
        if let Some(m) = models.into_iter().next() {
            return Some((i, m));
        }
        return Some((i, String::new()));
    }
    // Stale "<oldProviderId>/<model>" selection: clients cache the
    // prefixed id in localStorage, so deleting + re-adding a provider
    // (new ULID) leaves a prefix no row matches. Strip it when the
    // remainder is a model the fallback provider actually offers, or
    // when the prefix itself is ULID-shaped (our provider ids are
    // ULIDs; a bare slashy model id like OpenRouter "openai/gpt-…" is
    // neither). Otherwise the prefixed name reaches the upstream
    // verbatim and comes back 400 "Model is unavailable".
    if let Some((pid, rest)) = model_field.split_once('/') {
        if models.iter().any(|m| m == rest) || is_ulid_like(pid) {
            return Some((i, rest.to_string()));
        }
    }
    Some((i, model_field.to_string()))
}

/* ---------- OpenRouter free-model catalog (live, hourly-cached) ----------
 * OpenRouter rotates its free (:free) models constantly; a provider's
 * stored models_json snapshot goes stale within days and dead ids earn
 * upstream 404/429s. The catalog endpoint is public (no key needed), so
 * we fetch $0 chat models once an hour (process-wide) and splice them
 * into OpenRouter providers at read time — stored paid models and
 * manual picks are kept, stored :free entries are replaced wholesale.
 * Fetch failure falls back to the stored list untouched. */

const OR_CATALOG_URL: &str = "https://openrouter.ai/api/v1/models";
const OR_CACHE_TTL: Duration = Duration::from_secs(3600);
static OR_FREE_CACHE: OnceLock<Mutex<(Instant, Vec<String>)>> = OnceLock::new();

fn is_openrouter_base(base: &str) -> bool {
    base.contains("openrouter.ai")
}

fn is_free_entry(model: &str) -> bool {
    model.ends_with(":free") || model == "openrouter/free"
}

/// Free chat models from a catalog payload, preferred ids first.
fn parse_free_models(json: &serde_json::Value) -> Vec<String> {
    let Some(data) = json.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for m in data {
        let id = m.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() || !is_free_entry(id) {
            continue;
        }
        // Skip catalogs that cannot answer chat (music/image/embeddings)
        // when the entry declares its output modalities.
        if let Some(outs) = m
            .get("architecture")
            .and_then(|a| a.get("output_modalities"))
            .and_then(|v| v.as_array())
        {
            if !outs.iter().any(|o| o.as_str() == Some("text")) {
                continue;
            }
        }
        out.push(id.to_string());
    }
    out.sort_by_key(|id| match id.as_str() {
        "z-ai/glm-5.3:free" => 0,
        "openrouter/free" => 1,
        _ => 2,
    });
    out
}

async fn live_openrouter_free_models() -> Vec<String> {
    let cell =
        OR_FREE_CACHE.get_or_init(|| Mutex::new((Instant::now() - OR_CACHE_TTL, Vec::new())));
    if let Ok(guard) = cell.lock() {
        if guard.0.elapsed() < OR_CACHE_TTL {
            return guard.1.clone();
        }
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build();
    let mut fetched = None;
    if let Ok(client) = client {
        if let Ok(resp) = client.get(OR_CATALOG_URL).send().await {
            if let Ok(j) = resp.json::<serde_json::Value>().await {
                let models = parse_free_models(&j);
                if !models.is_empty() {
                    fetched = Some(models);
                }
            }
        }
    }
    match fetched {
        Some(models) => {
            if let Ok(mut guard) = cell.lock() {
                *guard = (Instant::now(), models.clone());
            }
            models
        }
        None => cell.lock().map(|g| g.1.clone()).unwrap_or_default(),
    }
}

/// The live free list, but only when some row actually points at OpenRouter.
async fn live_free_models(rows: &[db::ai::ProviderRow]) -> Vec<String> {
    if rows.iter().any(|r| is_openrouter_base(&r.base_url)) {
        live_openrouter_free_models().await
    } else {
        Vec::new()
    }
}

/// Stored models with OpenRouter's live free list spliced in, plus the
/// effective default (stored default if still offered; if it was a free
/// model that rotated away, the preferred live free model).
fn effective_models(row: &db::ai::ProviderRow, live_free: &[String]) -> (Vec<String>, String) {
    let stored = models_of(row);
    if !is_openrouter_base(&row.base_url) || live_free.is_empty() {
        return (stored, row.default_model.clone());
    }
    let mut out: Vec<String> = stored
        .iter()
        .filter(|m| !is_free_entry(m))
        .cloned()
        .collect();
    for f in live_free {
        if !out.contains(f) {
            out.push(f.clone());
        }
    }
    let def = if out.iter().any(|m| m == &row.default_model) {
        row.default_model.clone()
    } else if is_free_entry(&row.default_model) {
        live_free
            .first()
            .cloned()
            .unwrap_or_else(|| out.first().cloned().unwrap_or_default())
    } else {
        out.first().cloned().unwrap_or_default()
    };
    (out, def)
}

fn llm_models_value(rows: &[db::ai::ProviderRow], live_free: &[String]) -> serde_json::Value {
    let mut data: Vec<serde_json::Value> = Vec::new();
    let mut sorted: Vec<&db::ai::ProviderRow> =
        rows.iter().filter(|r| r.driver == "openai").collect();
    sorted.sort_by_key(|r| !r.is_default);
    for r in sorted {
        let (mut models, def) = effective_models(r, live_free);
        // Provider's effective default first: clients with no explicit
        // selection pick list[0], so it should be the provider default.
        if !def.is_empty() {
            models.sort_by_key(|a| a != &def);
        }
        for m in models {
            data.push(serde_json::json!({
                "id": format!("{}/{}", r.id, m),
                "object": "model",
                "created": 0,
                // Model only: the picker already groups rows under the
                // provider name, and "<provider> · <model>" truncates.
                "display_name": m,
            }));
        }
    }
    serde_json::json!({"object": "list", "data": data})
}

async fn llm_models(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let Ok(user_id) = uid(&ctx) else {
        return llm_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let _pool = s.pool.clone();
    let rows = s
        .read(move |c| db::ai::list_by_user(c, user_id))
        .unwrap_or_default();
    let live = live_free_models(&rows).await;
    json_ok(llm_models_value(&rows, &live))
}

async fn llm_chat_completions(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    body: web::types::Json<serde_json::Value>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let mut body = body.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return llm_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    if !body.is_object() {
        return llm_err(
            StatusCode::BAD_REQUEST,
            "request body must be a JSON object",
        );
    }
    let model_field = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let want_stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let _pool = s.pool.clone();
    let rows = s
        .read(move |c| db::ai::list_by_user(c, user_id))
        .unwrap_or_default();
    let Some((idx, upstream_model)) = resolve_llm_model(&rows, &model_field) else {
        return llm_err(
            StatusCode::NOT_FOUND,
            "No OpenAI-compatible AI provider configured. Add one in Settings → AI.",
        );
    };
    let (base, api_key, provider_name) = {
        let p = &rows[idx];
        (
            p.base_url.trim_end_matches('/').to_string(),
            p.api_key.clone(),
            p.name.clone(),
        )
    };
    body["model"] = serde_json::json!(upstream_model);
    llm_token_param(&mut body, &upstream_model);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build();
    let client = match client {
        Ok(c) => c,
        Err(_) => return llm_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to build request"),
    };
    let url = format!("{base}/chat/completions");
    let mut req = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {api_key}"));
    for (k, v) in extra_headers(&base) {
        req = req.header(k, v);
    }
    let resp = match req.body(body.to_string()).send().await {
        Ok(r) => r,
        Err(_) => {
            return llm_err(
                StatusCode::BAD_GATEWAY,
                &format!("Failed to reach {provider_name}. Check the base URL and your network."),
            )
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    if want_stream {
        // Keepalive comments during upstream silence (long reasoning
        // before the first token) so proxies/edge idle timeouts do
        // not cut the stream. Only when the upstream actually speaks
        // SSE: inserting comments into a JSON body would corrupt it.
        let is_sse = ct.to_ascii_lowercase().contains("text/event-stream");
        let mapped = if is_sse {
            PassthroughHeartbeat::new(resp.bytes_stream())
                .map(|r| {
                    r.map(|b| ntex::util::Bytes::from(b.to_vec()))
                        .map_err(|e| std::io::Error::other(e.to_string()))
                })
                .boxed()
        } else {
            resp.bytes_stream()
                .map(|r| {
                    r.map(|b| ntex::util::Bytes::from(b.to_vec()))
                        .map_err(|e| std::io::Error::other(e.to_string()))
                })
                .boxed()
        };
        return HttpResponse::Ok()
            .status(status)
            .content_type(ct)
            .streaming(mapped);
    }
    let text = resp.text().await.unwrap_or_default();
    HttpResponse::Ok()
        .status(status)
        .content_type(ct)
        .body(text)
}

// --- AI stock image search (builder find_images) ---
// External sources only: Openverse (primary, no key) with Wikimedia
// Commons fallback. License allowlist is CC0 / public domain / CC BY
// only — NC excluded (user pages are commercial), ND excluded (images
// get cropped/resized), BY-SA excluded for now (share-alike ambiguity).
// Results are hotlinked thumbnails; provenance rows are recorded so
// published pages can carry attribution and takedowns can find them.

#[derive(serde::Deserialize, Default)]
struct AiImagesBody {
    #[serde(default)]
    query: String,
    #[serde(default)]
    count: Option<i64>,
    #[serde(default)]
    orientation: Option<String>,
}

#[derive(serde::Serialize)]
struct AiImageOut {
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<i64>,
    alt: String,
    credit: String,
    license: String,
    source: String,
}

struct ImgCand {
    url: String,
    source_url: String,
    creator: String,
    license_name: String,
    license_url: String,
    source: String,
    width: i64,
    height: i64,
    alt: String,
}

impl ImgCand {
    fn credit(&self) -> String {
        if self.creator.is_empty() {
            self.license_name.clone()
        } else {
            format!("{} · {}", self.creator, self.license_name)
        }
    }

    fn to_out(&self, fallback_alt: &str) -> AiImageOut {
        AiImageOut {
            url: self.url.clone(),
            width: (self.width > 0).then_some(self.width),
            height: (self.height > 0).then_some(self.height),
            alt: if self.alt.is_empty() {
                fallback_alt.to_string()
            } else {
                self.alt.clone()
            },
            credit: self.credit(),
            license: self.license_name.clone(),
            source: self.source.clone(),
        }
    }

    fn to_new(&self) -> db::ai::NewImageSource {
        db::ai::NewImageSource {
            url: self.url.clone(),
            source_url: self.source_url.clone(),
            creator: self.creator.clone(),
            license_name: self.license_name.clone(),
            license_url: self.license_url.clone(),
            source: self.source.clone(),
            width: self.width,
            height: self.height,
        }
    }
}

fn orientation_ok(w: i64, h: i64, orientation: Option<&str>) -> bool {
    if w <= 0 || h <= 0 {
        return true;
    }
    match orientation {
        Some("landscape") => (w as f64) > (h as f64) * 1.15,
        Some("portrait") => (h as f64) > (w as f64) * 1.15,
        Some("square") => (w as f64) <= (h as f64) * 1.15 && (h as f64) <= (w as f64) * 1.15,
        _ => true,
    }
}

fn parse_openverse(
    v: &serde_json::Value,
    want: usize,
    orientation: Option<&str>,
    blocked: &std::collections::HashSet<String>,
) -> Vec<ImgCand> {
    let mut out: Vec<ImgCand> = Vec::new();
    let Some(results) = v.get("results").and_then(|r| r.as_array()) else {
        return out;
    };
    for r in results {
        if out.len() >= want {
            break;
        }
        let lic_raw = r
            .get("license")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let ver = r
            .get("license_version")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let (license_name, license_url) = match lic_raw.as_str() {
            "cc0" => (
                "CC0".to_string(),
                "https://creativecommons.org/publicdomain/zero/1.0/".to_string(),
            ),
            "pdm" => (
                "Public Domain".to_string(),
                "https://creativecommons.org/publicdomain/mark/1.0/".to_string(),
            ),
            "by" => {
                let v = if ver.is_empty() { "4.0" } else { ver };
                (
                    format!("CC BY {v}"),
                    format!("https://creativecommons.org/licenses/by/{v}/"),
                )
            }
            _ => continue,
        };
        let url = ["thumbnail", "url"]
            .iter()
            .filter_map(|k| r.get(*k).and_then(|x| x.as_str()))
            .find(|s| !s.is_empty())
            .unwrap_or("");
        if url.is_empty() || blocked.contains(url) || out.iter().any(|o: &ImgCand| o.url == url) {
            continue;
        }
        let w = r.get("width").and_then(|x| x.as_i64()).unwrap_or(0);
        let h = r.get("height").and_then(|x| x.as_i64()).unwrap_or(0);
        if !orientation_ok(w, h, orientation) {
            continue;
        }
        let mut creator = r
            .get("creator")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        creator.truncate(80);
        out.push(ImgCand {
            url: url.to_string(),
            source_url: r
                .get("foreign_landing_url")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            creator,
            license_name,
            license_url,
            source: "Openverse".into(),
            width: w,
            height: h,
            alt: r
                .get("title")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
        });
    }
    out
}

fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut intag = false;
    for ch in s.chars() {
        match ch {
            '<' => intag = true,
            '>' => intag = false,
            _ if !intag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn parse_wikimedia(
    v: &serde_json::Value,
    want: usize,
    orientation: Option<&str>,
    blocked: &std::collections::HashSet<String>,
) -> Vec<ImgCand> {
    let mut out: Vec<ImgCand> = Vec::new();
    let Some(pages) = v.pointer("/query/pages").and_then(|p| p.as_object()) else {
        return out;
    };
    for page in pages.values() {
        if out.len() >= want {
            break;
        }
        let Some(info) = page
            .get("imageinfo")
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
        else {
            continue;
        };
        let mime = info.get("mime").and_then(|x| x.as_str()).unwrap_or("");
        if !mime.starts_with("image/") {
            continue;
        }
        let meta = info.get("extmetadata");
        let lic_name = meta
            .and_then(|m| m.get("LicenseShortName"))
            .and_then(|x| x.get("value"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let up = lic_name.to_ascii_uppercase();
        let lic_ok = up.starts_with("CC0")
            || up.starts_with("PUBLIC DOMAIN")
            || (up.starts_with("CC BY")
                && !up.contains("-SA")
                && !up.contains("NC")
                && !up.contains("ND"));
        if !lic_ok {
            continue;
        }
        let url = ["thumburl", "url"]
            .iter()
            .filter_map(|k| info.get(*k).and_then(|x| x.as_str()))
            .find(|s| !s.is_empty())
            .unwrap_or("");
        if url.is_empty() || blocked.contains(url) || out.iter().any(|o: &ImgCand| o.url == url) {
            continue;
        }
        let w = info.get("width").and_then(|x| x.as_i64()).unwrap_or(0);
        let h = info.get("height").and_then(|x| x.as_i64()).unwrap_or(0);
        if !orientation_ok(w, h, orientation) {
            continue;
        }
        let artist_raw = meta
            .and_then(|m| m.get("Artist"))
            .and_then(|x| x.get("value"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let mut creator = strip_tags(artist_raw);
        creator.truncate(120);
        out.push(ImgCand {
            url: url.to_string(),
            source_url: info
                .get("url")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            creator,
            license_name: lic_name,
            license_url: meta
                .and_then(|m| m.get("LicenseUrl"))
                .and_then(|x| x.get("value"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            source: "Wikimedia Commons".into(),
            width: w,
            height: h,
            alt: page
                .get("title")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
        });
    }
    out
}

fn ai_image_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent("slugpost-rust (+https://slugpost.com)")
        .build()
        .ok()
}

async fn fetch_openverse(
    query: &str,
    count: usize,
    orientation: Option<&str>,
    blocked: &std::collections::HashSet<String>,
) -> Vec<ImgCand> {
    let Some(client) = ai_image_client() else {
        return Vec::new();
    };
    let Ok(mut url) = reqwest::Url::parse("https://api.openverse.org/v1/images/") else {
        return Vec::new();
    };
    let page_size = (count * 3).clamp(1, 60);
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("license_type", "commercial")
        .append_pair("filter_dead", "false")
        .append_pair("page_size", &page_size.to_string())
        .append_pair(
            "fields",
            "url,thumbnail,width,height,title,license,license_version,creator,foreign_landing_url",
        );
    let Ok(resp) = client.get(url).send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(v) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };
    parse_openverse(&v, count, orientation, blocked)
}

async fn fetch_wikimedia(
    query: &str,
    count: usize,
    orientation: Option<&str>,
    blocked: &std::collections::HashSet<String>,
) -> Vec<ImgCand> {
    let Some(client) = ai_image_client() else {
        return Vec::new();
    };
    let Ok(mut url) = reqwest::Url::parse("https://commons.wikimedia.org/w/api.php") else {
        return Vec::new();
    };
    let limit = (count * 3).clamp(1, 50);
    url.query_pairs_mut()
        .append_pair("action", "query")
        .append_pair("format", "json")
        .append_pair("generator", "search")
        .append_pair("gsrsearch", &format!("{query} filetype:bitmap"))
        .append_pair("gsrnamespace", "6")
        .append_pair("gsrlimit", &limit.to_string())
        .append_pair("prop", "imageinfo")
        .append_pair("iiprop", "url|size|mime|extmetadata")
        .append_pair("iiurlwidth", "1200");
    let Ok(resp) = client.get(url).send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(v) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };
    parse_wikimedia(&v, count, orientation, blocked)
}

/// Per-user sliding-window limit for the image search proxy (30/min):
/// the endpoint spends our egress on external APIs, so it cannot be
/// an anonymous or unbounded fetch oracle. Keyed by user (not IP) so
/// it stays correct behind Cloudflare.
fn ai_image_rate_ok(user_id: i64) -> bool {
    use std::collections::{HashMap, VecDeque};
    static HITS: OnceLock<Mutex<HashMap<i64, VecDeque<Instant>>>> = OnceLock::new();
    let map = HITS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap();
    if g.len() > 1024 {
        g.retain(|_, v| {
            v.back()
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        });
    }
    let entry = g.entry(user_id).or_default();
    while entry
        .front()
        .is_some_and(|t| t.elapsed() >= Duration::from_secs(60))
    {
        entry.pop_front();
    }
    if entry.len() >= 30 {
        return false;
    }
    entry.push_back(Instant::now());
    true
}

fn ai_images_err(status: StatusCode, msg: &str) -> HttpResponse {
    HttpResponse::Ok()
        .status(status)
        .content_type("application/json")
        .body(format!(
            "{{\"images\":[],\"error\":{}}}",
            serde_json::Value::String(msg.to_string())
        ))
}

async fn ai_images(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<AiImagesBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return ai_images_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let query = b.query.trim().to_string();
    if query.is_empty() || query.chars().count() > 200 {
        return ai_images_err(StatusCode::BAD_REQUEST, "query required (English keywords)");
    }
    if !ai_image_rate_ok(user_id) {
        return ai_images_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Image search rate limit exceeded. Wait a moment and try again.",
        );
    }
    let count = b.count.unwrap_or(4).clamp(1, 8) as usize;
    let orientation = match b.orientation.as_deref() {
        Some(o @ ("landscape" | "portrait" | "square")) => Some(o),
        _ => None,
    };
    let _pool = s.pool.clone();
    let blocked: std::collections::HashSet<String> = s
        .read(db::ai::blocked_image_urls)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut cands = fetch_openverse(&query, count, orientation, &blocked).await;
    if cands.len() < count {
        let mut more = fetch_wikimedia(&query, count - cands.len(), orientation, &blocked).await;
        for m in more.drain(..) {
            if cands.len() >= count {
                break;
            }
            if !cands.iter().any(|c| c.url == m.url) {
                cands.push(m);
            }
        }
    }
    if cands.is_empty() {
        return ai_images_err(
            StatusCode::OK,
            &format!(
                "No openly licensed images found for “{query}”; try different English keywords."
            ),
        );
    }
    let news: Vec<db::ai::NewImageSource> = cands.iter().map(|c| c.to_new()).collect();
    let pool = s.pool.clone();
    let q2 = query.clone();
    let _ = db::write(&pool, move |c| {
        db::ai::record_image_sources(c, user_id, &q2, &news)
    })
    .await;
    let images: Vec<AiImageOut> = cands.iter().map(|c| c.to_out(&query)).collect();
    HttpResponse::Ok()
        .content_type("application/json")
        .body(serde_json::json!({ "images": images }).to_string())
}

/// Emit an SSE comment frame after this much downstream silence.
const REWRITE_HEARTBEAT: Duration = Duration::from_secs(15);

/// Raw SSE passthrough with keepalive comments during upstream
/// silence. Comments are only inserted at a line boundary (stream
/// start or just after '\n') so a chunk that split a `data:` line
/// is never corrupted.
struct PassthroughHeartbeat {
    inner: Pin<Box<dyn Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>>,
    idle: Pin<Box<tokio::time::Sleep>>,
    at_line_start: bool,
}

impl PassthroughHeartbeat {
    fn new<S>(inner: S) -> Self
    where
        S: Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send + 'static,
    {
        Self {
            inner: Box::pin(inner),
            idle: Box::pin(tokio::time::sleep(REWRITE_HEARTBEAT)),
            at_line_start: true,
        }
    }

    fn arm_idle(&mut self) {
        self.idle
            .as_mut()
            .reset(tokio::time::Instant::now() + REWRITE_HEARTBEAT);
    }
}

impl Stream for PassthroughHeartbeat {
    type Item = Result<bytes::Bytes, reqwest::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                if !chunk.is_empty() {
                    self.at_line_start = chunk.last() == Some(&b'\n');
                }
                self.arm_idle();
                Poll::Ready(Some(Ok(chunk)))
            }
            other => {
                if matches!(other, Poll::Pending) && self.idle.as_mut().poll(cx).is_ready() {
                    self.arm_idle();
                    if self.at_line_start {
                        return Poll::Ready(Some(Ok(bytes::Bytes::from_static(
                            b": keepalive\n\n",
                        ))));
                    }
                    // Mid-line: a comment here would corrupt the split
                    // data line; wait for the next chunk boundary.
                    return Poll::Pending;
                }
                other
            }
        }
    }
}

/// Normalized SSE frames we emit: `{"delta":"…"}`, `{"error":"…"}`, `[DONE]`.
struct RewriteStream {
    inner: Pin<Box<dyn Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>>,
    buf: Vec<u8>,
    event: String,
    driver: Driver,
    /// Frames queued ahead (an error frame, then the terminal [DONE]).
    queued: std::collections::VecDeque<String>,
    /// Upstream exhausted and buffer drained: emit one [DONE], then end.
    closing: bool,
    closed: bool,
    /// Heartbeat timer: emits an SSE comment when no frame has been
    /// sent downstream for REWRITE_HEARTBEAT (e.g. long model reasoning
    /// before the first token) so idle timeouts in proxies/edge
    /// terminate the response instead of cutting the stream.
    idle: Pin<Box<tokio::time::Sleep>>,
}

impl RewriteStream {
    fn queue_error(&mut self, msg: &str) {
        self.queued.push_back(format!(
            "{{\"error\":{}}}",
            serde_json::Value::String(msg.to_string())
        ));
        self.closing = true;
    }

    fn arm_idle(&mut self) {
        self.idle
            .as_mut()
            .reset(tokio::time::Instant::now() + REWRITE_HEARTBEAT);
    }

    fn push_line(&mut self, line: &str) -> Option<String> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with(':') {
            return None;
        }
        match self.driver {
            Driver::OpenAI => {
                let payload = line.strip_prefix("data: ")?;
                if payload == "[DONE]" {
                    self.closing = true;
                    return None;
                }
                let v: serde_json::Value = serde_json::from_str(payload).ok()?;
                if let Some(msg) = v
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                {
                    if !msg.is_empty() {
                        self.queue_error(msg);
                        return None;
                    }
                }
                let delta = v
                    .get("choices")?
                    .get(0)?
                    .get("delta")?
                    .get("content")?
                    .as_str()?;
                if delta.is_empty() {
                    return None;
                }
                Some(format!(
                    "{{\"delta\":{}}}",
                    serde_json::Value::String(delta.to_string())
                ))
            }
            Driver::Anthropic => {
                if let Some(ev) = line.strip_prefix("event: ") {
                    self.event = ev.trim().to_string();
                    return None;
                }
                let payload = line.strip_prefix("data: ")?;
                match self.event.as_str() {
                    "content_block_delta" => {
                        let v: serde_json::Value = serde_json::from_str(payload).ok()?;
                        let text = v.get("delta")?.get("text")?.as_str()?;
                        if text.is_empty() {
                            return None;
                        }
                        Some(format!(
                            "{{\"delta\":{}}}",
                            serde_json::Value::String(text.to_string())
                        ))
                    }
                    "message_stop" => {
                        self.closing = true;
                        None
                    }
                    "error" => {
                        let v: Option<serde_json::Value> = serde_json::from_str(payload).ok();
                        let msg = v
                            .as_ref()
                            .and_then(|v| v.get("error"))
                            .and_then(|e| e.get("message"))
                            .and_then(|m| m.as_str())
                            .unwrap_or("upstream error");
                        self.queue_error(msg);
                        None
                    }
                    _ => None,
                }
            }
        }
    }
}

impl Stream for RewriteStream {
    type Item = Result<ntex::util::Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // 1. Queued frames first (error, then the terminal [DONE]).
        if let Some(frame) = self.queued.pop_front() {
            self.arm_idle();
            return Poll::Ready(Some(Ok(ntex::util::Bytes::from(format!(
                "data: {frame}\n\n"
            )))));
        }
        if self.closed {
            return Poll::Ready(None);
        }
        loop {
            // 2. Drain complete lines.
            while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = self.buf.drain(..=pos).collect();
                let line =
                    String::from_utf8_lossy(&raw[..raw.len().saturating_sub(1)]).into_owned();
                if let Some(frame) = self.push_line(&line) {
                    self.arm_idle();
                    return Poll::Ready(Some(Ok(ntex::util::Bytes::from(format!(
                        "data: {frame}\n\n"
                    )))));
                }
                if let Some(frame) = self.queued.pop_front() {
                    return Poll::Ready(Some(Ok(ntex::util::Bytes::from(format!(
                        "data: {frame}\n\n"
                    )))));
                }
                if self.closing && self.buf.is_empty() {
                    self.closing = false;
                    self.closed = true;
                    return Poll::Ready(Some(Ok(ntex::util::Bytes::from_static(
                        b"data: [DONE]\n\n",
                    ))));
                }
            }
            if self.closing && self.buf.is_empty() {
                self.closing = false;
                self.closed = true;
                return Poll::Ready(Some(Ok(ntex::util::Bytes::from_static(
                    b"data: [DONE]\n\n",
                ))));
            }
            // 3. Need more bytes.
            match self.inner.as_mut().poll_next(cx) {
                Poll::Ready(None) => {
                    // Flush any trailing partial line, then close exactly once.
                    if !self.buf.is_empty() {
                        let tail = String::from_utf8_lossy(&self.buf).into_owned();
                        self.buf.clear();
                        if let Some(frame) = self.push_line(&tail) {
                            return Poll::Ready(Some(Ok(ntex::util::Bytes::from(format!(
                                "data: {frame}\n\n"
                            )))));
                        }
                        if let Some(frame) = self.queued.pop_front() {
                            return Poll::Ready(Some(Ok(ntex::util::Bytes::from(format!(
                                "data: {frame}\n\n"
                            )))));
                        }
                    }
                    if self.closed {
                        return Poll::Ready(None);
                    }
                    self.closed = true;
                    return Poll::Ready(Some(Ok(ntex::util::Bytes::from_static(
                        b"data: [DONE]\n\n",
                    ))));
                }
                Poll::Ready(Some(Err(e))) => {
                    let msg = format!("Connection interrupted while streaming ({e}).");
                    self.closed = true;
                    return Poll::Ready(Some(Ok(ntex::util::Bytes::from(format!(
                        "data: {{\"error\":{}}}\n\n",
                        serde_json::Value::String(msg)
                    )))));
                }
                Poll::Ready(Some(Ok(chunk))) => {
                    self.buf.extend_from_slice(&chunk);
                }
                Poll::Pending => {
                    if self.idle.as_mut().poll(cx).is_ready() {
                        self.arm_idle();
                        return Poll::Ready(Some(Ok(ntex::util::Bytes::from_static(
                            b": keepalive\n\n",
                        ))));
                    }
                    return Poll::Pending;
                }
            }
        }
    }
}

/// Craft rules for HTML page work, distilled from the MotionSites Web
/// Builder skill (MIT License, Copyright (c) 2026 MotionSites — skill
/// instructions/references; its example prompts and media are excluded
/// and not redistributed here).
const HTML_CRAFT: &str = " Craft rules for a polished page: output one complete, self-contained HTML document (hand-written inline CSS in <style> preferred; pinned CDN libraries only for effects vanilla CSS/JS cannot do, e.g. three.js — avoid utility-class frameworks such as Tailwind Play CDN unless the brief truly needs them); set the page background on html,body in the first CSS rule to avoid a white flash; use semantic HTML with a real <title>, alt text and visible focus states; one accent colour and at most two font families; write sharp, specific copy — never lorem ipsum, placeholder boxes, invented prices, stats or discounts, or emoji as icons (inline SVG instead); keep motion to one restrained signature interaction and respect prefers-reduced-motion; no horizontal overflow at 360px; ensure readable contrast. Hero/layout safety: reserve at least 6rem of top padding under any fixed header; do not pin oversized hero content with min-height:100svh + flex-end — cap display headlines around 6.5rem so the hero still fits short viewports (embedded preview panes, landscape phones) without the first line hiding under the header; every content container keeps at least 1.25rem inline padding at all widths so text never touches the edges. If the content is fictional demo material, label it as demo in the page footer.";

/// Edit-intent counterpart to HTML_CRAFT: minimal-diff rules for the
/// HTML editor, where the user is adjusting an existing page — not
/// commissioning a new one. Kept short on purpose: the full craft
/// block made small edits balloon into whole-page rewrites.
const HTML_EDIT_CRAFT: &str = " Editing rules: change only what the instruction asks; preserve the existing structure, classes, IDs, inline styles, scripts and design tokens unless instructed otherwise; keep <head>, <title> and meta intact when editing body content; if the sent text is a fragment or section, return only that fragment edited — no added doctype/html/head; match existing formatting; never rename classes or remove attributes the page may depend on; when touching layout keep alt text, visible focus states, readable contrast and no horizontal overflow at 360px.";

fn rewrite_instruction(
    instruction: &str,
    mode: &str,
    content_type: &str,
    intent: &str,
) -> Option<String> {
    if !instruction.trim().is_empty() {
        // Intent splits creation (/publish: craft block + complete
        // document) from editing (editors: minimal-diff rules).
        // Anything but the explicit "create" is treated as edit.
        let create = intent == "create";
        let guard = if content_type == "html" {
            if create {
                " Return only the complete HTML document, no markdown code fences, no preamble or explanation."
            } else {
                " Return only the edited HTML, no markdown code fences, no preamble or explanation."
            }
        } else if content_type == "markdown" {
            if create {
                " Return only the Markdown post, no HTML tags (unless in the original), no code fences around the whole response, no preamble or explanation."
            } else {
                " Return only the edited Markdown, no HTML tags (unless in the original), no code fences around the whole response, no preamble or explanation."
            }
        } else {
            " Return only the edited text, no preamble or explanation."
        };
        let craft = if content_type == "html" {
            if create {
                HTML_CRAFT
            } else {
                HTML_EDIT_CRAFT
            }
        } else {
            ""
        };
        Some(format!("{}{}{}", instruction.trim(), guard, craft))
    } else {
        mode_instruction(mode).map(|i| i.to_string())
    }
}

async fn rewrite(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<RewriteBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        // SSE errors must also be events (EventSource can't read status).
        return sse_err("authentication required");
    };
    let instruction = match rewrite_instruction(&b.instruction, &b.mode, &b.content_type, &b.intent)
    {
        Some(i) => i,
        None => return sse_err("Unknown rewrite mode."),
    };
    if b.text.trim().is_empty() && b.instruction.trim().is_empty() {
        return sse_err("No text to rewrite.");
    }
    let _pool = s.pool.clone();
    let pid = b.provider_id.clone();
    let row = s
        .read(move |c| db::ai::get(c, &pid, user_id))
        .unwrap_or(None);
    let Some(p) = row else {
        return sse_err("Provider not found.");
    };
    let model = if b.model.trim().is_empty() {
        p.default_model.clone()
    } else {
        b.model.trim().to_string()
    };
    if model.is_empty() {
        return sse_err(
            "No model selected. Set a default model for this provider in Settings → AI.",
        );
    }
    let up = build_upstream(&p, &model, &instruction, &b.text);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build();
    let client = match client {
        Ok(c) => c,
        Err(_) => return sse_err("Internal error: failed to build request."),
    };
    let mut req = client
        .post(&up.url)
        .body(up.body)
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream");
    for (k, v) in &up.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(_) => {
            let msg = format!(
                "Failed to reach {}. Check the base URL and your network.",
                up.provider_name
            );
            return sse_err(&msg);
        }
    };
    if !resp.status().is_success() {
        tracing::warn!(provider = %up.provider_name, status = resp.status().as_u16(), model = %model, "ai rewrite upstream rejected");
        let msg = format!(
            "{} returned HTTP {}. Check your API key and quota.",
            up.provider_name,
            resp.status().as_u16()
        );
        return sse_err(&msg);
    }
    let stream = RewriteStream {
        inner: Box::pin(resp.bytes_stream()),
        buf: Vec::new(),
        event: String::new(),
        driver: up.driver,
        queued: std::collections::VecDeque::new(),
        closing: false,
        closed: false,
        idle: Box::pin(tokio::time::sleep(REWRITE_HEARTBEAT)),
    };
    HttpResponse::Ok()
        .content_type("text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .streaming(stream)
}

/// Immediate SSE error body: one error frame + exactly one terminal [DONE].
/// Line-counted (not substring): the JSON error payload may itself contain
/// the text "[DONE]" — only `data: [DONE]` lines are terminal.
pub(crate) fn sse_error_body(msg: &str) -> String {
    let err = format!(
        "{{\"error\":{}}}",
        serde_json::Value::String(msg.to_string())
    );
    let body = format!("data: {err}\n\ndata: [DONE]\n\n");
    debug_assert_eq!(body.lines().filter(|l| *l == "data: [DONE]").count(), 1);
    body
}

/// Immediate SSE error (EventSource ignores HTTP status bodies).
fn sse_err(msg: &str) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(sse_error_body(msg))
}

async fn ai_page(_s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let body = templates::s(templates::AiT {});
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "AI Providers — SlugPost",
        super::posts::slug_user(&ctx),
        "",
        body,
    ))
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use ntex::http::StatusCode;

    struct NeverStream;

    impl futures_core::Stream for NeverStream {
        type Item = Result<bytes::Bytes, reqwest::Error>;
        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            std::task::Poll::Pending
        }
    }

    #[tokio::test]
    async fn rewrite_stream_heartbeat_when_idle() {
        use std::pin::Pin;
        use std::task::{Context, Poll};
        use std::time::Duration;

        use futures_core::Stream as _;

        use super::{Driver, RewriteStream};

        // Long model reasoning = upstream silence. The stream must emit
        // a keepalive comment instead of leaving the connection idle
        // for proxies/edge timeouts to reap.
        let mut stream = RewriteStream {
            inner: Box::pin(NeverStream),
            buf: Vec::new(),
            event: String::new(),
            driver: Driver::OpenAI,
            queued: std::collections::VecDeque::new(),
            closing: false,
            closed: false,
            idle: Box::pin(tokio::time::sleep(Duration::from_millis(20))),
        };
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Pending
        ));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(matches!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Ready(Some(Ok(_)))
        ));
        // Re-armed (15s): quiet again until the next interval.
        assert!(matches!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Pending
        ));
    }

    #[tokio::test]
    async fn passthrough_heartbeat_when_idle() {
        use std::pin::Pin;
        use std::task::{Context, Poll};
        use std::time::Duration;

        use futures_core::Stream as _;

        use super::PassthroughHeartbeat;

        // Silent upstream at a line boundary: emit one keepalive
        // comment, then stay quiet until the next interval.
        let mut stream = PassthroughHeartbeat::new(NeverStream);
        stream
            .idle
            .as_mut()
            .reset(tokio::time::Instant::now() + Duration::from_millis(20));
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Pending
        ));
        tokio::time::sleep(Duration::from_millis(60)).await;
        match Pin::new(&mut stream).poll_next(&mut cx) {
            Poll::Ready(Some(Ok(bytes))) => assert_eq!(&bytes[..], b": keepalive\n\n"),
            other => panic!("expected keepalive comment, got {other:?}"),
        }
        assert!(matches!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Pending
        ));
    }

    #[test]
    fn parse_openverse_license_allowlist() {
        use super::parse_openverse;
        let v: serde_json::Value = serde_json::json!({"results": [
            {"url":"https://img.test/by.jpg","thumbnail":"https://img.test/by-thumb.jpg","width":800,"height":600,"title":"Cat","license":"by","license_version":"4.0","creator":"Jane","foreign_landing_url":"https://source.test/by"},
            {"url":"https://img.test/nc.jpg","thumbnail":"","width":800,"height":600,"title":"NC","license":"by-nc","license_version":"4.0","creator":"Bo","foreign_landing_url":""},
            {"url":"https://img.test/cc0.jpg","width":600,"height":800,"title":"Dog","license":"cc0","license_version":"1.0","creator":"","foreign_landing_url":"https://source.test/cc0"},
            {"url":"https://img.test/sa.jpg","width":800,"height":600,"title":"SA","license":"by-sa","license_version":"4.0","creator":"Al","foreign_landing_url":""}
        ]});
        let blocked = std::collections::HashSet::new();
        let out = parse_openverse(&v, 8, None, &blocked);
        assert_eq!(out.len(), 2, "only CC BY and CC0 pass the allowlist");
        assert_eq!(
            out[0].url, "https://img.test/by-thumb.jpg",
            "thumbnail preferred over original"
        );
        assert_eq!(out[0].credit(), "Jane · CC BY 4.0");
        assert_eq!(out[1].license_name, "CC0");
        // Blocked URLs and orientation filter both apply.
        let mut blocked = std::collections::HashSet::new();
        blocked.insert("https://img.test/by-thumb.jpg".to_string());
        let out = parse_openverse(&v, 8, Some("portrait"), &blocked);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].url, "https://img.test/cc0.jpg");
    }

    #[test]
    fn parse_wikimedia_license_allowlist() {
        use super::parse_wikimedia;
        let v: serde_json::Value = serde_json::json!({"query":{"pages":{
            "1":{"title":"File:A.jpg","imageinfo":[{"url":"https://up.test/a.jpg","thumburl":"https://up.test/a-800.jpg","width":1200,"height":900,"mime":"image/jpeg","extmetadata":{"LicenseShortName":{"value":"CC BY 4.0"},"LicenseUrl":{"value":"https://creativecommons.org/licenses/by/4.0/"},"Artist":{"value":"<a href=\"#\">Jane Doe</a>"}}}]},
            "2":{"title":"File:B.jpg","imageinfo":[{"url":"https://up.test/b.jpg","width":1200,"height":900,"mime":"image/jpeg","extmetadata":{"LicenseShortName":{"value":"CC BY-SA 4.0"},"Artist":{"value":"Bo"}}}]},
            "3":{"title":"File:C.jpg","imageinfo":[{"url":"https://up.test/c.jpg","thumburl":"https://up.test/c-800.jpg","width":900,"height":1200,"mime":"image/png","extmetadata":{"LicenseShortName":{"value":"CC0 1.0"},"Artist":{"value":"<b>Al</b> &amp; Co"}}}]},
            "4":{"title":"File:D.jpg","imageinfo":[{"url":"https://up.test/d.jpg","width":900,"height":900,"mime":"image/jpeg","extmetadata":{"LicenseShortName":{"value":"CC BY-NC 4.0"},"Artist":{"value":"Dee"}}}]}
        }}});
        let blocked = std::collections::HashSet::new();
        let out = parse_wikimedia(&v, 8, None, &blocked);
        assert_eq!(out.len(), 2, "CC BY-SA and CC BY-NC are excluded");
        assert_eq!(
            out[0].url, "https://up.test/a-800.jpg",
            "thumburl preferred"
        );
        assert_eq!(out[0].creator, "Jane Doe", "artist HTML stripped");
        assert_eq!(out[1].creator, "Al & Co", "entities decoded");
        assert_eq!(out[1].license_name, "CC0 1.0");
    }

    #[ntex::test]
    async fn ai_images_auth_and_validation() {
        let mut t = testsupport::T::new(true).await;
        let (s, _, b) = t.post_json("/api/ai-images", "{\"query\":\"cats\"}").await;
        assert!(
            s == StatusCode::UNAUTHORIZED && b.contains("authentication required"),
            "{b}"
        );
        let mut t = testsupport::T::login("imgs@t.id").await;
        let (s, _, b) = t.post_json("/api/ai-images", "{}").await;
        assert!(
            s == StatusCode::BAD_REQUEST && b.contains("query required"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn ai_guards_and_crud() {
        let mut t = testsupport::T::new(true).await;
        let (s, h, _) = t.get_full("/setting/ai").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get("location").unwrap(), "/login");
        let (s, b) = t.get_json("/api/ai/providers").await;
        assert!(
            s == StatusCode::UNAUTHORIZED && b.contains("authentication required"),
            "{b}"
        );
        let mut t = testsupport::T::login("ai@t.id").await;
        let (s, b) = t.get("/setting/ai").await;
        assert!(s == StatusCode::OK && b.contains("AI Providers"), "{b}");
        let (s, b) = t.get_json("/api/ai/providers").await;
        assert!(s == StatusCode::OK && b.contains("\"providers\":[]"), "{b}");
        // validation
        let (s, _, b) = t.post_json("/api/ai/providers", "{}").await;
        assert!(s == StatusCode::BAD_REQUEST && b.contains("name"), "{b}");
        // create
        let (s, _, b) = t.post_json("/api/ai/providers", "{\"name\":\"Test\",\"driver\":\"openai\",\"base_url\":\"https://x.test/v1\",\"api_key\":\"sk-1\",\"models\":[\"m1\"],\"default_model\":\"m1\"}").await;
        assert!(
            s == StatusCode::CREATED && b.contains("\"name\":\"Test\""),
            "{b}"
        );
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        let id = v["provider"]["id"].as_str().unwrap().to_string();
        assert!(!b.contains("sk-1"), "raw key must never leak: {b}");
        // update with sentinel keeps key
        let (s, _, b) = t.put_json(&format!("/api/ai/providers/{id}"), "{\"name\":\"T2\",\"driver\":\"openai\",\"base_url\":\"https://x.test/v1\",\"api_key\":\"********\",\"models\":[\"m1\"],\"default_model\":\"m1\"}").await;
        assert!(s == StatusCode::OK && b.contains("T2"), "{b}");
        // rewrite hits unreachable upstream → error framed as SSE events
        let (s, h, b) = t.post_json("/api/ai/rewrite", &format!("{{\"provider_id\":\"{id}\",\"mode\":\"improve\",\"text\":\"hi\",\"model\":\"\"}}")).await;
        assert_eq!(s, StatusCode::OK);
        assert!(h
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("text/event-stream"));
        assert!(b.contains("Failed to reach") && b.contains("[DONE]"), "{b}");
        // set default + delete
        let (s, _, _) = t
            .post_json(&format!("/api/ai/providers/{id}/default"), "{}")
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, _) = t.delete(&format!("/api/ai/providers/{id}")).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }

    fn row(driver: &str, base_url: &str, max_tokens: i64) -> crate::db::ai::ProviderRow {
        crate::db::ai::ProviderRow {
            id: "p1".into(),
            user_id: 1,
            name: "T".into(),
            driver: driver.into(),
            base_url: base_url.into(),
            api_key: "sk-test".into(),
            models_json: "[]".into(),
            default_model: String::new(),
            is_default: false,
            max_tokens,
        }
    }

    fn header<'a>(up: &'a super::Upstream, key: &str) -> Option<&'a str> {
        up.headers
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn upstream_openai_omits_deprecated_max_tokens_by_default() {
        let up = super::build_upstream(
            &row("openai", "https://api.openai.com/v1", 0),
            "gpt-5.6-luna",
            "sys",
            "hi",
        );
        let body: serde_json::Value = serde_json::from_str(&up.body).unwrap();
        assert!(
            body.get("max_tokens").is_none(),
            "max_tokens is rejected by GPT-5+: {body}"
        );
        assert!(
            body.get("max_completion_tokens").is_none(),
            "no cap unless the user set one: {body}"
        );
        assert!(up.url.ends_with("/chat/completions"), "{}", up.url);
        assert_eq!(header(&up, "Authorization"), Some("Bearer sk-test"));
        assert_eq!(header(&up, "User-Agent"), Some("slugpost-ai/1.0"));
        assert_eq!(header(&up, "x-opencode-session"), None);
    }

    #[test]
    fn upstream_openai_explicit_cap_uses_max_completion_tokens() {
        let up = super::build_upstream(
            &row("openai", "https://api.openai.com/v1", 4096),
            "gpt-5",
            "sys",
            "hi",
        );
        let body: serde_json::Value = serde_json::from_str(&up.body).unwrap();
        assert_eq!(body["max_completion_tokens"], 4096);
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn upstream_opencode_gets_session_header() {
        // Go endpoints 400 MissingSessionID without x-opencode-session.
        let up = super::build_upstream(
            &row("openai", "https://opencode.ai/inference/go/openai/v1", 0),
            "glm-5.3",
            "sys",
            "hi",
        );
        assert_eq!(
            header(&up, "x-opencode-session"),
            Some("slugpost-ai-rewrite-v1")
        );
        let up = super::build_upstream(
            &row(
                "anthropic",
                "https://opencode.ai/inference/go/anthropic/v1",
                0,
            ),
            "qwen3.8-max",
            "sys",
            "hi",
        );
        assert_eq!(
            header(&up, "x-opencode-session"),
            Some("slugpost-ai-rewrite-v1")
        );
    }

    #[test]
    fn upstream_anthropic_keeps_required_max_tokens_and_dual_auth() {
        let up = super::build_upstream(
            &row("anthropic", "https://api.anthropic.com/v1", 0),
            "claude-sonnet-5",
            "sys",
            "hi",
        );
        let body: serde_json::Value = serde_json::from_str(&up.body).unwrap();
        assert_eq!(body["max_tokens"], 65536);
        assert!(up.url.ends_with("/messages"), "{}", up.url);
        assert_eq!(header(&up, "x-api-key"), Some("sk-test"));
        assert_eq!(header(&up, "Authorization"), Some("Bearer sk-test"));
        assert_eq!(header(&up, "anthropic-version"), Some("2026-10-21"));
    }

    #[test]
    fn llm_models_value_prefixes_and_skips_anthropic() {
        let mut a = row("openai", "https://opencode.ai/inference/go/openai/v1", 0);
        a.id = "p1".into();
        a.name = "Go".into();
        a.is_default = true;
        a.models_json = "[\"glm-5.3\",\"kimi-k3\"]".into();
        let mut b = row("anthropic", "https://api.anthropic.com/v1", 0);
        b.id = "p2".into();
        b.models_json = "[\"claude-sonnet-5\"]".into();
        let v = super::llm_models_value(&[b, a], &[]);
        let data = v["data"].as_array().unwrap();
        assert_eq!(
            data.len(),
            2,
            "anthropic-driver providers are excluded: {v}"
        );
        assert_eq!(data[0]["id"], "p1/glm-5.3");
        assert_eq!(data[0]["display_name"], "glm-5.3");
        assert_eq!(data[1]["id"], "p1/kimi-k3");
    }

    #[test]
    fn openrouter_live_free_parse_and_merge() {
        // parse: only $0 chat entries survive; music/embeddings/paid drop
        let j: serde_json::Value = serde_json::from_str(
            r#"{"data":[
                {"id":"z-ai/glm-5.3:free","architecture":{"output_modalities":["text"]}},
                {"id":"google/lyria-4","architecture":{"output_modalities":["audio"]}},
                {"id":"some/music:free","architecture":{"output_modalities":["audio"]}},
                {"id":"openai/gpt-5.5","architecture":{"output_modalities":["text"]}},
                {"id":"nvidia/nemotron-3.5-super-vl:free","architecture":{"output_modalities":["text"]}},
                {"id":"openrouter/free","architecture":{"output_modalities":["text"]}}
            ]}"#,
        )
        .unwrap();
        let live = super::parse_free_models(&j);
        assert_eq!(
            live,
            [
                "z-ai/glm-5.3:free",
                "openrouter/free",
                "nvidia/nemotron-3.5-super-vl:free"
            ]
        );

        // merge: stored :free entries (incl. rotated-away ones) are
        // replaced by the live list; paid picks survive; a dead free
        // default falls back to the preferred live free model
        let mut r = row("openai", "https://openrouter.ai/api/v1", 0);
        r.models_json = "[\"dead-model:free\",\"openai/gpt-5.5\",\"openrouter/free\"]".into();
        r.default_model = "dead-model:free".into();
        let (models, def) = super::effective_models(&r, &live);
        assert_eq!(
            models,
            [
                "openai/gpt-5.5",
                "z-ai/glm-5.3:free",
                "openrouter/free",
                "nvidia/nemotron-3.5-super-vl:free"
            ]
        );
        assert_eq!(def, "z-ai/glm-5.3:free");

        // still-live default wins; empty live list = stored untouched;
        // non-OpenRouter bases never merge
        r.default_model = "openai/gpt-5.5".into();
        let (_, def) = super::effective_models(&r, &live);
        assert_eq!(def, "openai/gpt-5.5");
        let (models, def) = super::effective_models(&r, &[]);
        assert_eq!(
            models,
            ["dead-model:free", "openai/gpt-5.5", "openrouter/free"]
        );
        assert_eq!(def, "openai/gpt-5.5");
        r.base_url = "https://api.openai.com/v1".into();
        let (models, _) = super::effective_models(&r, &live);
        assert_eq!(
            models,
            ["dead-model:free", "openai/gpt-5.5", "openrouter/free"]
        );
    }

    #[test]
    fn rewrite_instruction_html_gets_craft_rules() {
        // Create intent (/publish): full craft block + complete-document guard.
        let html = super::rewrite_instruction("make a hero", "improve", "html", "create").unwrap();
        assert!(html.contains("make a hero"), "{html}");
        assert!(
            html.contains("Return only the complete HTML document"),
            "{html}"
        );
        assert!(html.contains("prefers-reduced-motion"), "{html}");
        assert!(html.contains("never lorem ipsum"), "{html}");
        assert!(html.contains("100svh"), "{html}");
        assert!(html.contains("1.25rem inline padding"), "{html}");
        assert!(html.contains("hand-written inline CSS"), "{html}");
        assert!(!html.contains("Editing rules"), "{html}");
        // Edit intent (editors, and the default when intent is absent):
        // minimal-diff editing rules, NO creation craft block.
        for intent in ["edit", ""] {
            let edit =
                super::rewrite_instruction("make a hero", "improve", "html", intent).unwrap();
            assert!(edit.contains("Return only the edited HTML"), "{edit}");
            assert!(edit.contains("Editing rules"), "{edit}");
            assert!(edit.contains("never rename classes"), "{edit}");
            assert!(!edit.contains("prefers-reduced-motion"), "{edit}");
            assert!(!edit.contains("100svh"), "{edit}");
        }
        // Markdown: create guard differs, never any craft block.
        let md_create =
            super::rewrite_instruction("make a hero", "improve", "markdown", "create").unwrap();
        assert!(
            md_create.contains("Return only the Markdown post"),
            "{md_create}"
        );
        let md = super::rewrite_instruction("make a hero", "improve", "markdown", "edit").unwrap();
        assert!(md.contains("Return only the edited Markdown"), "{md}");
        assert!(!md.contains("prefers-reduced-motion"), "{md}");
        // Mode-only path stays the plain mode text, no craft block.
        let mode = super::rewrite_instruction("", "improve", "html", "create").unwrap();
        assert!(mode.starts_with("Improve the following text"), "{mode}");
        assert!(!mode.contains("prefers-reduced-motion"), "{mode}");
        assert!(super::rewrite_instruction("", "nope", "html", "edit").is_none());
    }

    #[test]
    fn llm_resolve_and_token_param() {
        let mut a = row("openai", "https://x.test/v1", 0);
        a.id = "p1".into();
        a.is_default = true;
        a.models_json = "[\"glm-5.3\",\"openai/gpt-5.5\"]".into();
        a.default_model = "glm-5.3".into();
        let mut b = row("anthropic", "https://api.anthropic.com/v1", 0);
        b.id = "p2".into();
        let rows = vec![a, b];
        // prefixed hit (model may itself contain slashes)
        let (i, m) = super::resolve_llm_model(&rows, "p1/openai/gpt-5.5").unwrap();
        assert_eq!((i, m.as_str()), (0, "openai/gpt-5.5"));
        // anthropic prefix never resolves → default openai fallback, model unchanged
        let (i, m) = super::resolve_llm_model(&rows, "p2/claude-sonnet-5").unwrap();
        assert_eq!((i, m.as_str()), (0, "p2/claude-sonnet-5"));
        // stale "<oldProviderId>/<model>" (deleted provider, ULID prefix):
        // stripped in the fallback, whether or not the model is still
        // offered — forwarding the prefix verbatim earns upstream 400
        // "Model is unavailable"
        let (i, m) = super::resolve_llm_model(&rows, "01ARZ3NDEKTSV4RRFFQ69G5FAV/glm-5.3").unwrap();
        assert_eq!((i, m.as_str()), (0, "glm-5.3"));
        let (i, m) =
            super::resolve_llm_model(&rows, "01ARZ3NDEKTSV4RRFFQ69G5FAV/openai/gpt-5.5").unwrap();
        assert_eq!((i, m.as_str()), (0, "openai/gpt-5.5"));
        let (i, m) =
            super::resolve_llm_model(&rows, "01ARZ3NDEKTSV4RRFFQ69G5FAV/some-model").unwrap();
        assert_eq!((i, m.as_str()), (0, "some-model"));
        // bare slashy model id that is not offered stays untouched
        let (i, m) = super::resolve_llm_model(&rows, "openai/gpt-9").unwrap();
        assert_eq!((i, m.as_str()), (0, "openai/gpt-9"));
        // empty selection → provider default
        let (i, m) = super::resolve_llm_model(&rows, "").unwrap();
        assert_eq!((i, m.as_str()), (0, "glm-5.3"));
        // no openai-driver provider at all → None
        let only_anthropic = vec![row("anthropic", "https://api.anthropic.com/v1", 0)];
        assert!(super::resolve_llm_model(&only_anthropic, "p2/claude-sonnet-5").is_none());
        // token param rename only for modern OpenAI models
        let mut body = serde_json::json!({"max_tokens": 4096});
        super::llm_token_param(&mut body, "gpt-5.6-luna");
        assert_eq!(body["max_completion_tokens"], 4096);
        assert!(body.get("max_tokens").is_none());
        let mut body = serde_json::json!({"max_tokens": 4096});
        super::llm_token_param(&mut body, "glm-5.3");
        assert_eq!(body["max_tokens"], 4096);
        assert!(body.get("max_completion_tokens").is_none());
        let mut body = serde_json::json!({"max_tokens": 1, "max_completion_tokens": 2});
        super::llm_token_param(&mut body, "o3-mini");
        assert_eq!(body["max_completion_tokens"], 2);
        assert!(body.get("max_tokens").is_none());
        assert!(super::modern_openai_model("gpt-6.1-sol"));
        assert!(!super::modern_openai_model("gpt-4.1"));
        assert!(!super::modern_openai_model("deepseek-v4-pro"));
    }

    #[ntex::test]
    async fn llm_proxy_edges() {
        let mut t = testsupport::T::new(true).await;
        let (s, b) = t.get_json("/api/ai/llm/models").await;
        assert!(
            s == StatusCode::UNAUTHORIZED && b.contains("authentication required"),
            "{b}"
        );
        let mut t = testsupport::T::login("llm@t.id").await;
        let (s, b) = t.get_json("/api/ai/llm/models").await;
        assert!(s == StatusCode::OK && b.contains("\"data\":[]"), "{b}");
        let (s, _, b) = t
            .post_json(
                "/api/ai/llm/chat/completions",
                "{\"model\":\"x/y\",\"messages\":[]}",
            )
            .await;
        assert!(
            s == StatusCode::NOT_FOUND && b.contains("No OpenAI-compatible"),
            "{b}"
        );
        // one openai-driver + one anthropic-driver provider
        let (s, _, b) = t.post_json("/api/ai/providers", "{\"name\":\"Stub\",\"driver\":\"openai\",\"base_url\":\"https://x.test/v1\",\"api_key\":\"sk-1\",\"models\":[\"stub-model\"],\"default_model\":\"stub-model\",\"is_default\":true}").await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        let pid = v["provider"]["id"].as_str().unwrap().to_string();
        let (s, _, _) = t.post_json("/api/ai/providers", "{\"name\":\"Anth\",\"driver\":\"anthropic\",\"base_url\":\"https://api.anthropic.com/v1\",\"api_key\":\"sk-2\",\"models\":[\"claude-sonnet-5\"],\"default_model\":\"claude-sonnet-5\"}").await;
        assert_eq!(s, StatusCode::CREATED);
        let (s, b) = t.get_json("/api/ai/llm/models").await;
        assert!(
            s == StatusCode::OK
                && b.contains(&format!("{pid}/stub-model"))
                && !b.contains("claude-sonnet-5"),
            "{b}"
        );
        // unreachable upstream → 502 in OpenAI error shape
        let (s, _, b) = t.post_json("/api/ai/llm/chat/completions", &format!("{{\"model\":\"{pid}/stub-model\",\"messages\":[{{\"role\":\"user\",\"content\":\"hi\"}}]}}")).await;
        assert!(
            s == StatusCode::BAD_GATEWAY && b.contains("Failed to reach Stub"),
            "{s} {b}"
        );
    }
}
