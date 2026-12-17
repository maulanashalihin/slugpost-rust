use std::{
    pin::Pin,
    task::{Context, Poll},
};

use axum::{
    Router,
    extract::{Path, State},
    response::Html,
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse,
        sse::{Event, Sse},
    },
    routing::{get, post, put},
};
use futures_core::Stream;

use super::{AppState, Ctx};
use crate::{db, templates};

/// AI providers + SSE rewrite (port of v2 handlers/ai.go + services/ai.go).
/// Providers speak OpenAI-compatible /chat/completions or Anthropic
/// /messages; the backend proxies + normalizes both into
/// `data: {"delta":"…"}` events ending with `data: [DONE]`.
pub fn routes() -> Router<AppState> {
    let authed = Router::new()
        .route("/setting/ai", get(ai_page))
        .route_layer(axum::middleware::from_fn(super::require_auth));
    Router::new()
        .route("/api/ai/providers", get(list_providers).post(create_provider))
        .route("/api/ai/providers/{id}", put(update_provider).delete(delete_provider))
        .route("/api/ai/providers/{id}/default", post(set_default))
        .route("/api/ai/rewrite", post(rewrite))
        .route("/api/ai/llm/models", get(llm_models))
        .route("/api/ai/llm/chat/completions", post(llm_chat_completions))
        .merge(authed)
}

fn json_err(status: StatusCode, msg: &str) -> (StatusCode, HeaderMap, String) {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    (status, h, format!("{{\"success\":false,\"error\":\"{msg}\"}}"))
}

fn json_ok(v: serde_json::Value) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], v.to_string())
}

fn uid(ctx: &Ctx) -> Result<i64, (StatusCode, HeaderMap, String)> {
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

// --- provider CRUD (mirror v2 /api/ai/providers*) ---

async fn list_providers(State(s): State<AppState>, ctx: Ctx) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let pool = s.pool.clone();
    let rows = db::blocking(&pool, move |c| db::ai::list_by_user(c, user_id)).await.unwrap_or_default();
    let out: Vec<_> = rows.iter().map(view_of).collect();
    json_ok(serde_json::json!({"providers": out})).into_response()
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
    State(s): State<AppState>,
    ctx: Ctx,
    axum::Json(b): axum::Json<ProviderBody>,
) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let base = match validate_body(&b, true) {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m).into_response(),
    };
    let id = new_ulid();
    let models_json = serde_json::to_string(&b.models).unwrap_or_else(|_| "[]".into());
    let pool = s.pool.clone();
    let (iid, iname, idriver, ibase, ikey, imodels, idef, idefault, itok) =
        (id.clone(), b.name.trim().to_string(), b.driver.clone(), base.clone(), b.api_key.trim().to_string(),
         models_json.clone(), b.default_model.clone(), b.is_default, b.max_tokens);
    let created = db::write(&pool, move |c| {
        db::ai::create(c, &iid, user_id, &iname, &idriver, &ibase, &ikey, &imodels, &idef, idefault, itok)
    })
    .await
    .is_ok();
    // re-read for the view (cheap, single row)
    let pool = s.pool.clone();
    let full = db::blocking(&pool, move |c| db::ai::get(c, &id, user_id)).await.unwrap_or(None);
    match (created, full) {
        (true, Some(r)) => (StatusCode::CREATED, json_ok(serde_json::json!({"success": true, "provider": view_of(&r)})).into_response()).into_response(),
        _ => json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to add provider").into_response(),
    }
}

async fn update_provider(
    State(s): State<AppState>,
    ctx: Ctx,
    Path(id): Path<String>,
    axum::Json(b): axum::Json<ProviderBody>,
) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let base = match validate_body(&b, false) {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m).into_response(),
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
            c, &iid, user_id, b.name.trim(), &b.driver, &base, key.as_deref(),
            &models_json, &b.default_model, b.is_default, b.max_tokens,
        )
    })
    .await
    .unwrap_or(false);
    if !ok {
        return json_err(StatusCode::NOT_FOUND, "provider not found").into_response();
    }
    let pool = s.pool.clone();
    match db::blocking(&pool, move |c| db::ai::get(c, &id, user_id)).await.unwrap_or(None) {
        Some(r) => json_ok(serde_json::json!({"success": true, "provider": view_of(&r)})).into_response(),
        None => json_err(StatusCode::NOT_FOUND, "provider not found").into_response(),
    }
}

async fn delete_provider(State(s): State<AppState>, ctx: Ctx, Path(id): Path<String>) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let pool = s.pool.clone();
    let iid = id.clone();
    let res = db::write(&pool, move |c| db::ai::delete_owned(c, &iid, user_id)).await.unwrap_or((false, false));
    let (gone, was_default) = res;
    if !gone {
        return json_err(StatusCode::NOT_FOUND, "provider not found").into_response();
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
    (StatusCode::NO_CONTENT, String::new()).into_response()
}

async fn set_default(State(s): State<AppState>, ctx: Ctx, Path(id): Path<String>) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let pool = s.pool.clone();
    match db::write(&pool, move |c| db::ai::set_default(c, &id, user_id)).await {
        Ok(true) => json_ok(serde_json::json!({"ok": true})).into_response(),
        _ => json_err(StatusCode::NOT_FOUND, "provider not found").into_response(),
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
        let max_tokens = if p.max_tokens > 0 { p.max_tokens } else { 65536 };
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

fn llm_err(status: StatusCode, msg: &str) -> (StatusCode, HeaderMap, String) {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    (
        status,
        h,
        serde_json::json!({"error": {"message": msg, "type": "invalid_request_error"}}).to_string(),
    )
}

/// GPT-5+ / o-series reject `max_tokens`; they want `max_completion_tokens`.
fn modern_openai_model(m: &str) -> bool {
    if let Some(rest) = m.strip_prefix("gpt-") {
        return rest.chars().next().is_some_and(|c| ('5'..='9').contains(&c));
    }
    m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") || m.starts_with("chatgpt-")
}

/// Rename `max_tokens` to `max_completion_tokens` for modern OpenAI
/// models (compat endpoints keep accepting the old name as-is).
fn llm_token_param(body: &mut serde_json::Value, upstream_model: &str) {
    if !modern_openai_model(upstream_model) {
        return;
    }
    let Some(obj) = body.as_object_mut() else { return };
    if obj.contains_key("max_completion_tokens") {
        obj.remove("max_tokens");
    } else if let Some(v) = obj.remove("max_tokens") {
        obj.insert("max_completion_tokens".into(), v);
    }
}

/// `<provider_id>/<model>` → (row index, upstream model). Falls back to
/// the user's default OpenAI-driver provider with the model unchanged.
fn resolve_llm_model(rows: &[db::ai::ProviderRow], model_field: &str) -> Option<(usize, String)> {
    if let Some((pid, rest)) = model_field.split_once('/') {
        if let Some((i, _)) = rows.iter().enumerate().find(|(_, r)| r.id == pid && r.driver == "openai") {
            return Some((i, rest.to_string()));
        }
    }
    let i = rows
        .iter()
        .position(|r| r.driver == "openai" && r.is_default)
        .or_else(|| rows.iter().position(|r| r.driver == "openai"))?;
    Some((i, model_field.to_string()))
}

fn llm_models_value(rows: &[db::ai::ProviderRow]) -> serde_json::Value {
    let mut data: Vec<serde_json::Value> = Vec::new();
    let mut sorted: Vec<&db::ai::ProviderRow> = rows.iter().filter(|r| r.driver == "openai").collect();
    sorted.sort_by_key(|r| !r.is_default);
    for r in sorted {
        let mut models: Vec<String> = serde_json::from_str(&r.models_json).unwrap_or_default();
        // Provider's default model first: clients that have no explicit
        // selection pick list[0], so it should be the provider default.
        if !r.default_model.is_empty() {
            models.sort_by_key(|a| a != &r.default_model);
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

async fn llm_models(State(s): State<AppState>, ctx: Ctx) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return llm_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let pool = s.pool.clone();
    let rows = db::blocking(&pool, move |c| db::ai::list_by_user(c, user_id)).await.unwrap_or_default();
    json_ok(llm_models_value(&rows)).into_response()
}

async fn llm_chat_completions(
    State(s): State<AppState>,
    ctx: Ctx,
    axum::Json(mut body): axum::Json<serde_json::Value>,
) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return llm_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    if !body.is_object() {
        return llm_err(StatusCode::BAD_REQUEST, "request body must be a JSON object").into_response();
    }
    let model_field = body.get("model").and_then(|m| m.as_str()).unwrap_or("").to_string();
    let want_stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    let pool = s.pool.clone();
    let rows = db::blocking(&pool, move |c| db::ai::list_by_user(c, user_id)).await.unwrap_or_default();
    let Some((idx, upstream_model)) = resolve_llm_model(&rows, &model_field) else {
        return llm_err(
            StatusCode::NOT_FOUND,
            "No OpenAI-compatible AI provider configured. Add one in Settings → AI.",
        )
        .into_response();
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
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(300)).build();
    let client = match client {
        Ok(c) => c,
        Err(_) => return llm_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to build request").into_response(),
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
            .into_response()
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
        let body = axum::body::Body::from_stream(resp.bytes_stream());
        return (status, [(header::CONTENT_TYPE, ct)], body).into_response();
    }
    let text = resp.text().await.unwrap_or_default();
    (status, [(header::CONTENT_TYPE, ct)], text).into_response()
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
}

impl RewriteStream {
    fn queue_error(&mut self, msg: &str) {
        self.queued.push_back(format!("{{\"error\":{}}}", serde_json::Value::String(msg.to_string())));
        self.closing = true;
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
                if let Some(msg) = v.get("error").and_then(|e| e.get("message")).and_then(|m| m.as_str()) {
                    if !msg.is_empty() {
                        self.queue_error(msg);
                        return None;
                    }
                }
                let delta = v.get("choices")?.get(0)?.get("delta")?.get("content")?.as_str()?;
                if delta.is_empty() {
                    return None;
                }
                Some(format!("{{\"delta\":{}}}", serde_json::Value::String(delta.to_string())))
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
                        Some(format!("{{\"delta\":{}}}", serde_json::Value::String(text.to_string())))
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
    type Item = Result<Event, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // 1. Queued frames first (error, then the terminal [DONE]).
        if let Some(frame) = self.queued.pop_front() {
            return Poll::Ready(Some(Ok(Event::default().data(frame))));
        }
        if self.closed {
            return Poll::Ready(None);
        }
        loop {
            // 2. Drain complete lines.
            while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = self.buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&raw[..raw.len().saturating_sub(1)]).into_owned();
                if let Some(frame) = self.push_line(&line) {
                    return Poll::Ready(Some(Ok(Event::default().data(frame))));
                }
                if let Some(frame) = self.queued.pop_front() {
                    return Poll::Ready(Some(Ok(Event::default().data(frame))));
                }
                if self.closing && self.buf.is_empty() {
                    self.closing = false;
                    self.closed = true;
                    return Poll::Ready(Some(Ok(Event::default().data("[DONE]"))));
                }
            }
            if self.closing && self.buf.is_empty() {
                self.closing = false;
                self.closed = true;
                return Poll::Ready(Some(Ok(Event::default().data("[DONE]"))));
            }
            // 3. Need more bytes.
            match self.inner.as_mut().poll_next(cx) {
                Poll::Ready(None) => {
                    // Flush any trailing partial line, then close exactly once.
                    if !self.buf.is_empty() {
                        let tail = String::from_utf8_lossy(&self.buf).into_owned();
                        self.buf.clear();
                        if let Some(frame) = self.push_line(&tail) {
                            return Poll::Ready(Some(Ok(Event::default().data(frame))));
                        }
                        if let Some(frame) = self.queued.pop_front() {
                            return Poll::Ready(Some(Ok(Event::default().data(frame))));
                        }
                    }
                    if self.closed {
                        return Poll::Ready(None);
                    }
                    self.closed = true;
                    return Poll::Ready(Some(Ok(Event::default().data("[DONE]"))));
                }
                Poll::Ready(Some(Err(e))) => {
                    let msg = format!("Connection interrupted while streaming ({e}).");
                    self.closed = true;
                    return Poll::Ready(Some(Ok(Event::default().data(format!("{{\"error\":{}}}", serde_json::Value::String(msg))))));
                }
                Poll::Ready(Some(Ok(chunk))) => {
                    self.buf.extend_from_slice(&chunk);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}


async fn rewrite(
    State(s): State<AppState>,
    ctx: Ctx,
    axum::Json(b): axum::Json<RewriteBody>,
) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        // SSE errors must also be events (EventSource can't read status).
        return sse_err("authentication required").into_response();
    };
    let instruction = if !b.instruction.trim().is_empty() {
        let guard = if b.content_type == "html" {
            " Return only the edited HTML, no markdown code fences, no preamble or explanation."
        } else if b.content_type == "markdown" {
            " Return only the edited Markdown, no HTML tags (unless in the original), no code fences around the whole response, no preamble or explanation."
        } else {
            " Return only the edited text, no preamble or explanation."
        };
        format!("{}{}", b.instruction.trim(), guard)
    } else {
        match mode_instruction(&b.mode) {
            Some(i) => i.to_string(),
            None => return sse_err("Unknown rewrite mode.").into_response(),
        }
    };
    if b.text.trim().is_empty() && b.instruction.trim().is_empty() {
        return sse_err("No text to rewrite.").into_response();
    }
    let pool = s.pool.clone();
    let pid = b.provider_id.clone();
    let row = db::blocking(&pool, move |c| db::ai::get(c, &pid, user_id)).await.unwrap_or(None);
    let Some(p) = row else {
        return sse_err("Provider not found.").into_response();
    };
    let model = if b.model.trim().is_empty() { p.default_model.clone() } else { b.model.trim().to_string() };
    if model.is_empty() {
        return sse_err("No model selected. Set a default model for this provider in Settings → AI.").into_response();
    }
    let up = build_upstream(&p, &model, &instruction, &b.text);
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(300)).build();
    let client = match client {
        Ok(c) => c,
        Err(_) => return sse_err("Internal error: failed to build request.").into_response(),
    };
    let mut req = client.post(&up.url).body(up.body).header("Content-Type", "application/json").header("Accept", "text/event-stream");
    for (k, v) in &up.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(_) => {
            let msg = format!("Failed to reach {}. Check the base URL and your network.", up.provider_name);
            return sse_err(&msg).into_response();
        }
    };
    if !resp.status().is_success() {
        let msg = format!("{} returned HTTP {}. Check your API key and quota.", up.provider_name, resp.status().as_u16());
        return sse_err(&msg).into_response();
    }
    let stream = RewriteStream {
        inner: Box::pin(resp.bytes_stream()),
        buf: Vec::new(),
        event: String::new(),
        driver: up.driver,
        queued: std::collections::VecDeque::new(),
        closing: false,
        closed: false,
    };
    Sse::new(stream).into_response()
}

/// Immediate SSE error body: one error frame + exactly one terminal [DONE].
/// Line-counted (not substring): the JSON error payload may itself contain
/// the text "[DONE]" — only `data: [DONE]` lines are terminal.
pub(crate) fn sse_error_body(msg: &str) -> String {
    let err = format!("{{\"error\":{}}}", serde_json::Value::String(msg.to_string()));
    let body = format!("data: {err}\n\ndata: [DONE]\n\n");
    debug_assert_eq!(body.lines().filter(|l| *l == "data: [DONE]").count(), 1);
    body
}

/// Immediate SSE error (EventSource ignores HTTP status bodies).
fn sse_err(msg: &str) -> impl IntoResponse {
    let body = sse_error_body(msg);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
}

async fn ai_page(State(_s): State<AppState>, ctx: Ctx) -> impl IntoResponse {
    let body = templates::s(templates::AiT {});
    Html(templates::slug_page_with_title(&ctx.csrf, "AI Providers — SlugPost", super::posts::slug_user(&ctx), "", body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use axum::http::StatusCode;

    #[tokio::test]
    async fn ai_guards_and_crud() {
        let mut t = testsupport::T::new(true);
        let (s, h, _) = t.get_full("/setting/ai").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get("location").unwrap(), "/login");
        let (s, b) = t.get_json("/api/ai/providers").await;
        assert!(s == StatusCode::UNAUTHORIZED && b.contains("authentication required"), "{b}");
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
        assert!(s == StatusCode::CREATED && b.contains("\"name\":\"Test\""), "{b}");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        let id = v["provider"]["id"].as_str().unwrap().to_string();
        assert!(!b.contains("sk-1"), "raw key must never leak: {b}");
        // update with sentinel keeps key
        let (s, _, b) = t.put_json(&format!("/api/ai/providers/{id}"), "{\"name\":\"T2\",\"driver\":\"openai\",\"base_url\":\"https://x.test/v1\",\"api_key\":\"********\",\"models\":[\"m1\"],\"default_model\":\"m1\"}").await;
        assert!(s == StatusCode::OK && b.contains("T2"), "{b}");
        // rewrite hits unreachable upstream → error framed as SSE events
        let (s, h, b) = t.post_json("/api/ai/rewrite", &format!("{{\"provider_id\":\"{id}\",\"mode\":\"improve\",\"text\":\"hi\",\"model\":\"\"}}")).await;
        assert_eq!(s, StatusCode::OK);
        assert!(h.get("content-type").unwrap().to_str().unwrap().contains("text/event-stream"));
        assert!(b.contains("Failed to reach") && b.contains("[DONE]"), "{b}");
        // set default + delete
        let (s, _, _) = t.post_json(&format!("/api/ai/providers/{id}/default"), "{}").await;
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
        up.headers.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn upstream_openai_omits_deprecated_max_tokens_by_default() {
        let up = super::build_upstream(&row("openai", "https://api.openai.com/v1", 0), "gpt-5.6-luna", "sys", "hi");
        let body: serde_json::Value = serde_json::from_str(&up.body).unwrap();
        assert!(body.get("max_tokens").is_none(), "max_tokens is rejected by GPT-5+: {body}");
        assert!(body.get("max_completion_tokens").is_none(), "no cap unless the user set one: {body}");
        assert!(up.url.ends_with("/chat/completions"), "{}", up.url);
        assert_eq!(header(&up, "Authorization"), Some("Bearer sk-test"));
        assert_eq!(header(&up, "User-Agent"), Some("slugpost-ai/1.0"));
        assert_eq!(header(&up, "x-opencode-session"), None);
    }

    #[test]
    fn upstream_openai_explicit_cap_uses_max_completion_tokens() {
        let up = super::build_upstream(&row("openai", "https://api.openai.com/v1", 4096), "gpt-5", "sys", "hi");
        let body: serde_json::Value = serde_json::from_str(&up.body).unwrap();
        assert_eq!(body["max_completion_tokens"], 4096);
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn upstream_opencode_gets_session_header() {
        // Go endpoints 400 MissingSessionID without x-opencode-session.
        let up = super::build_upstream(
            &row("openai", "https://opencode.ai/inference/go/openai/v1", 0),
            "glm-5.3", "sys", "hi",
        );
        assert_eq!(header(&up, "x-opencode-session"), Some("slugpost-ai-rewrite-v1"));
        let up = super::build_upstream(
            &row("anthropic", "https://opencode.ai/inference/go/anthropic/v1", 0),
            "qwen3.8-max", "sys", "hi",
        );
        assert_eq!(header(&up, "x-opencode-session"), Some("slugpost-ai-rewrite-v1"));
    }

    #[test]
    fn upstream_anthropic_keeps_required_max_tokens_and_dual_auth() {
        let up = super::build_upstream(&row("anthropic", "https://api.anthropic.com/v1", 0), "claude-sonnet-5", "sys", "hi");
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
        let v = super::llm_models_value(&[b, a]);
        let data = v["data"].as_array().unwrap();
        assert_eq!(data.len(), 2, "anthropic-driver providers are excluded: {v}");
        assert_eq!(data[0]["id"], "p1/glm-5.3");
        assert_eq!(data[0]["display_name"], "glm-5.3");
        assert_eq!(data[1]["id"], "p1/kimi-k3");
    }

    #[test]
    fn llm_resolve_and_token_param() {
        let mut a = row("openai", "https://x.test/v1", 0);
        a.id = "p1".into();
        a.is_default = true;
        let mut b = row("anthropic", "https://api.anthropic.com/v1", 0);
        b.id = "p2".into();
        let rows = vec![a, b];
        // prefixed hit (model may itself contain slashes)
        let (i, m) = super::resolve_llm_model(&rows, "p1/openai/gpt-5.5").unwrap();
        assert_eq!((i, m.as_str()), (0, "openai/gpt-5.5"));
        // anthropic prefix never resolves → default openai fallback, model unchanged
        let (i, m) = super::resolve_llm_model(&rows, "p2/claude-sonnet-5").unwrap();
        assert_eq!((i, m.as_str()), (0, "p2/claude-sonnet-5"));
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

    #[tokio::test]
    async fn llm_proxy_edges() {
        let mut t = testsupport::T::new(true);
        let (s, b) = t.get_json("/api/ai/llm/models").await;
        assert!(s == StatusCode::UNAUTHORIZED && b.contains("authentication required"), "{b}");
        let mut t = testsupport::T::login("llm@t.id").await;
        let (s, b) = t.get_json("/api/ai/llm/models").await;
        assert!(s == StatusCode::OK && b.contains("\"data\":[]"), "{b}");
        let (s, _, b) = t.post_json("/api/ai/llm/chat/completions", "{\"model\":\"x/y\",\"messages\":[]}").await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("No OpenAI-compatible"), "{b}");
        // one openai-driver + one anthropic-driver provider
        let (s, _, b) = t.post_json("/api/ai/providers", "{\"name\":\"Stub\",\"driver\":\"openai\",\"base_url\":\"https://x.test/v1\",\"api_key\":\"sk-1\",\"models\":[\"stub-model\"],\"default_model\":\"stub-model\",\"is_default\":true}").await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        let pid = v["provider"]["id"].as_str().unwrap().to_string();
        let (s, _, _) = t.post_json("/api/ai/providers", "{\"name\":\"Anth\",\"driver\":\"anthropic\",\"base_url\":\"https://api.anthropic.com/v1\",\"api_key\":\"sk-2\",\"models\":[\"claude-sonnet-5\"],\"default_model\":\"claude-sonnet-5\"}").await;
        assert_eq!(s, StatusCode::CREATED);
        let (s, b) = t.get_json("/api/ai/llm/models").await;
        assert!(s == StatusCode::OK && b.contains(&format!("{pid}/stub-model")) && !b.contains("claude-sonnet-5"), "{b}");
        // unreachable upstream → 502 in OpenAI error shape
        let (s, _, b) = t.post_json("/api/ai/llm/chat/completions", &format!("{{\"model\":\"{pid}/stub-model\",\"messages\":[{{\"role\":\"user\",\"content\":\"hi\"}}]}}")).await;
        assert!(s == StatusCode::BAD_GATEWAY && b.contains("Failed to reach Stub"), "{s} {b}");
    }
}
