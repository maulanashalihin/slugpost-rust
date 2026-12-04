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
    let created = db::blocking(&pool, move |c| {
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
    let ok = db::blocking(&pool, move |c| {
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
    let res = db::blocking(&pool, move |c| db::ai::delete_owned(c, &iid, user_id)).await.unwrap_or((false, false));
    let (gone, was_default) = res;
    if !gone {
        return json_err(StatusCode::NOT_FOUND, "provider not found").into_response();
    }
    if was_default {
        // Promote the first remaining provider (v2 behavior).
        let pool = s.pool.clone();
        let _ = db::blocking(&pool, move |c| {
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
    match db::blocking(&pool, move |c| db::ai::set_default(c, &id, user_id)).await {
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

fn build_upstream(p: &db::ai::ProviderRow, model: &str, instruction: &str, text: &str) -> Upstream {
    let max_tokens = if p.max_tokens > 0 { p.max_tokens } else { 65536 };
    let base = p.base_url.trim_end_matches('/').to_string();
    if p.driver == "anthropic" {
        let body = serde_json::json!({
            "model": model, "max_tokens": max_tokens, "stream": true,
            "system": instruction, "messages": [{"role": "user", "content": text}],
        });
        Upstream {
            url: format!("{base}/messages"),
            headers: vec![
                ("x-api-key".into(), p.api_key.clone()),
                ("Authorization".into(), format!("Bearer {}", p.api_key)),
                ("anthropic-version".into(), "2023-06-01".into()),
            ],
            body: body.to_string(),
            driver: Driver::Anthropic,
            provider_name: p.name.clone(),
        }
    } else {
        let body = serde_json::json!({
            "model": model, "stream": true, "max_tokens": max_tokens,
            "messages": [{"role": "system", "content": instruction}, {"role": "user", "content": text}],
        });
        Upstream {
            url: format!("{base}/chat/completions"),
            headers: vec![("Authorization".into(), format!("Bearer {}", p.api_key))],
            body: body.to_string(),
            driver: Driver::OpenAI,
            provider_name: p.name.clone(),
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
}
