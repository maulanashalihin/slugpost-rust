use axum::{
    Router,
    extract::{FromRequest, Multipart, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use serde::Deserialize;

use super::{AppState, posts};
use crate::{auth, db};

/// REST API v1 + moderation API (port of v2 setupAPIV1Routes +
/// setupModerationRoutes). Bearer-only, no session/CSRF — these routers
/// live in the machine group. Error shape mirrors v2: {error}.
pub fn v1_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/posts", get(v1_list).post(v1_create))
        .route("/api/v1/posts/{slug}", get(v1_get).put(v1_update).delete(v1_delete))
        // Multipart publish (curl-only clients, no local runtime) reads the
        // whole body; cap it explicitly instead of axum's 2 MB default.
        .layer(axum::extract::DefaultBodyLimit::max(3 * 1024 * 1024))
}

pub fn moderation_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/moderation/posts", get(mod_list))
        .route("/api/v1/moderation/all", get(mod_all))
        .route("/api/v1/moderation/posts/{id}", get(mod_get).delete(mod_delete))
        .route("/api/v1/moderation/posts/{id}/verify", post(mod_verify))
        .route("/api/v1/moderation/slug/{slug}", get(mod_get_by_slug))
}

fn json_err(status: StatusCode, msg: &str) -> impl IntoResponse {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    (status, h, format!("{{\"success\":false,\"error\":\"{msg}\"}}"))
}

fn json_ok(v: serde_json::Value) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], v.to_string())
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

fn ct_eq(a: &str, b: &str) -> bool {
    super::domains::ct_eq(a, b)
}

/// User id for a personal API key (`slugpost_…`), or 401.
async fn api_user(s: &AppState, headers: &HeaderMap) -> Result<i64, impl IntoResponse> {
    let Some(raw) = bearer(headers) else {
        return Err(json_err(StatusCode::UNAUTHORIZED, "authentication required"));
    };
    if !raw.starts_with("slugpost_") {
        return Err(json_err(StatusCode::UNAUTHORIZED, "authentication required"));
    }
    let hash = auth::token::hash_token(&raw);
    let pool = s.pool.clone();
    let hash2 = hash.clone();
    // Named tokens first (device-approved or manual), legacy column as
    // fallback so pre-existing keys keep working.
    let token = db::blocking(&pool, move |c| db::tokens::by_hash(c, &hash2)).await.unwrap_or(None);
    if let Some(tok) = token {
        // Refresh last-used at most hourly — the hot path stays read-only
        // in the common case.
        if posts::now_secs() - tok.last_used_at > 3600 {
            let pool = s.pool.clone();
            let _ = db::write(&pool, move |c| db::tokens::touch(c, tok.id, posts::now_secs())).await;
        }
        return Ok(tok.user_id);
    }
    let row = db::blocking(&pool, move |c| db::users::by_api_key_hash(c, &hash)).await.unwrap_or(None);
    match row {
        Some(u) => Ok(u.id),
        None => Err(json_err(StatusCode::UNAUTHORIZED, "authentication required")),
    }
}

fn post_json(s: &AppState, p: &db::posts::PostRow) -> serde_json::Value {
    let base = s.cfg.base_url.trim_end_matches('/');
    serde_json::json!({
        "id": p.id, "slug": p.slug, "title": p.title, "content": p.content,
        "format": p.format, "status": p.status, "visibility": p.visibility,
        "description": p.description, "thumbnail": p.thumbnail,
        "view_count": p.view_count, "author_id": p.author_id,
        "edit_token": p.edit_token, "domain": p.domain,
        "public_url": if p.domain.is_empty() { format!("{base}/{}", p.slug) } else { format!("https://{}/{}", p.domain, p.slug) },
        "edit_url": format!("/{}/edit/{}", p.slug, p.edit_token),
        "created_at": p.created_at, "updated_at": p.updated_at,
    })
}

// --- v1 posts ---

async fn v1_list(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let uid = match api_user(&s, &headers).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    let pool = s.pool.clone();
    let rows = db::blocking(&pool, move |c| db::posts::list_by_author(c, uid)).await.unwrap_or_default();
    let posts: Vec<_> = rows.iter().map(|p| post_json(&s, p)).collect();
    let n = posts.len();
    json_ok(serde_json::json!({"success": true, "posts": posts, "count": n})).into_response()
}

#[derive(Deserialize, Default)]
struct DomainQuery {
    #[serde(default)]
    domain: String,
}

fn ns_of(raw: &str) -> String {
    db::domains::normalize(raw)
}

async fn v1_lookup(s: &AppState, slug: &str, ns: &str, uid: i64) -> Result<db::posts::PostRow, impl IntoResponse> {
    let pool = s.pool.clone();
    let (sg, dm) = (slug.to_string(), ns.to_string());
    let row = db::blocking(&pool, move |c| db::posts::by_slug(c, &sg, &dm)).await.unwrap_or(None);
    match row {
        // Quarantined posts are admin-owned until restored (owner API
        // must not bypass the review queue either).
        Some(p) if p.author_id == Some(uid) && p.moderation_status != "quarantined" => Ok(p),
        // Other owners' posts (or missing) 404 — no existence leak.
        _ => Err(json_err(StatusCode::NOT_FOUND, "post not found")),
    }
}

async fn v1_get(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<DomainQuery>,
) -> impl IntoResponse {
    let uid = match api_user(&s, &headers).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    match v1_lookup(&s, &slug, &ns_of(&q.domain), uid).await {
        Ok(p) => json_ok(serde_json::json!({"success": true, "post": post_json(&s, &p)})).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn v1_create(
    State(s): State<AppState>,
    headers: HeaderMap,
    req: Request,
) -> impl IntoResponse {
    let uid = match api_user(&s, &headers).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    // JSON or multipart/form-data (curl-only clients: -F content=@file.html).
    // Both shape into the same PublishRequest (same validation path).
    let req = match parse_body(req).await {
        Ok(BodyData::Json(body)) => posts::PublishRequest {
            content: str_of(&body, "content"),
            slug: str_of(&body, "slug"),
            title: str_of(&body, "title"),
            format: str_of(&body, "format"),
            status: str_of(&body, "status"),
            domain: str_of(&body, "domain"),
            builder_doc: str_of(&body, "builder_doc"),
            builder_fonts: str_of(&body, "builder_fonts"),
            description: str_of(&body, "description"),
            visibility: str_of(&body, "visibility"),
            scheduled_at: i64_of(&body, "scheduled_at"),
            expires_at: i64_of(&body, "expires_at"),
        },
        Ok(BodyData::Form(f)) => posts::PublishRequest {
            content: form_str(&f, "content"),
            slug: form_str(&f, "slug"),
            title: form_str(&f, "title"),
            format: form_str(&f, "format"),
            status: form_str(&f, "status"),
            domain: form_str(&f, "domain"),
            builder_doc: form_str(&f, "builder_doc"),
            builder_fonts: form_str(&f, "builder_fonts"),
            description: form_str(&f, "description"),
            visibility: form_str(&f, "visibility"),
            scheduled_at: form_i64(&f, "scheduled_at"),
            expires_at: form_i64(&f, "expires_at"),
        },
        Err((st, m)) => return json_err(st, &m).into_response(),
    };
    match posts::do_publish(&s, req, Some(uid), true).await {
        Ok(p) => {
            let pool = s.pool.clone();
            let row = db::blocking(&pool, move |c| db::posts::by_id(c, &p.id)).await.unwrap_or(None);
            match row {
                Some(r) => (StatusCode::CREATED, json_ok(serde_json::json!({"success": true, "post": post_json(&s, &r)})).into_response()).into_response(),
                None => json_err(StatusCode::INTERNAL_SERVER_ERROR, "publish failed").into_response(),
            }
        }
        Err((st, m)) => json_err(st, &m).into_response(),
    }
}

fn str_of(v: &serde_json::Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn i64_of(v: &serde_json::Value, k: &str) -> i64 {
    v.get(k).and_then(|x| x.as_i64()).unwrap_or(0)
}

const MAX_BODY: usize = 3 * 1024 * 1024;

enum BodyData {
    Json(serde_json::Value),
    Form(std::collections::HashMap<String, String>),
}

/// Parse a create/update body as JSON or multipart/form-data. The
/// multipart path exists so publish works with nothing but curl
/// (`curl -F content=@index.html -F format=html …`) — no local
/// python/node/jq needed to JSON-escape a whole HTML file.
async fn parse_body(req: Request) -> Result<BodyData, (StatusCode, String)> {
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("multipart/form-data"));
    if is_multipart {
        let mut mp = Multipart::from_request(req, &())
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        let mut fields = std::collections::HashMap::new();
        while let Some(field) = mp.next_field().await.map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))? {
            let name = field.name().unwrap_or("").to_string();
            let bytes = field.bytes().await.map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
            if bytes.len() > MAX_BODY {
                return Err((StatusCode::PAYLOAD_TOO_LARGE, "request body too large".into()));
            }
            fields.insert(name, String::from_utf8_lossy(&bytes).into_owned());
        }
        return Ok(BodyData::Form(fields));
    }
    let bytes = axum::body::to_bytes(req.into_body(), MAX_BODY)
        .await
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "request body too large".to_string()))?;
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid JSON body".to_string()))?;
    Ok(BodyData::Json(v))
}

fn form_str(f: &std::collections::HashMap<String, String>, k: &str) -> String {
    f.get(k).cloned().unwrap_or_default()
}

fn form_i64(f: &std::collections::HashMap<String, String>, k: &str) -> i64 {
    f.get(k).and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

#[derive(Deserialize, Default)]
struct UpdateBody {
    #[serde(default)]
    content: String,
    #[serde(default)]
    format: String,
    #[serde(default)]
    status: String,
    domain: Option<String>,
    #[serde(default)]
    scheduled_at: i64,
    #[serde(default)]
    expires_at: i64,
    /// public/unlisted/password/private. Empty = keep current.
    #[serde(default)]
    visibility: String,
}

async fn v1_update(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<DomainQuery>,
    req: Request,
) -> impl IntoResponse {
    let uid = match api_user(&s, &headers).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    let b: UpdateBody = match parse_body(req).await {
        Ok(BodyData::Json(v)) => match serde_json::from_value(v) {
            Ok(x) => x,
            Err(_) => return json_err(StatusCode::BAD_REQUEST, "invalid JSON body").into_response(),
        },
        Ok(BodyData::Form(f)) => UpdateBody {
            content: form_str(&f, "content"),
            format: form_str(&f, "format"),
            status: form_str(&f, "status"),
            domain: f.get("domain").cloned(),
            scheduled_at: form_i64(&f, "scheduled_at"),
            expires_at: form_i64(&f, "expires_at"),
            visibility: form_str(&f, "visibility"),
        },
        Err((st, m)) => return json_err(st, &m).into_response(),
    };
    let ns = ns_of(&q.domain);
    let p = match v1_lookup(&s, &slug, &ns, uid).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    if b.content.trim().is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "content is required").into_response();
    }
    let errs = crate::validate::post_content(&b.content, if b.format.is_empty() { &p.format } else { &b.format });
    if !errs.is_empty() {
        if let Some(m) = errs.get("content") {
            return json_err(StatusCode::BAD_REQUEST, m).into_response();
        }
        return json_err(StatusCode::BAD_REQUEST, "invalid format; must be 'markdown', 'html', or 'builder'").into_response();
    }
    let format = if b.format.is_empty() { p.format.clone() } else { b.format.clone() };
    let mut title = crate::markdown::extract_title(&b.content, &format);
    if title.is_empty() {
        title = p.title.clone();
    }
    let scheduled_at = if b.scheduled_at > 0 { Some(b.scheduled_at / 1000) } else { p.scheduled_at };
    let expires_at = if b.expires_at > 0 { Some(b.expires_at / 1000) } else { p.expires_at };
    let mut status = if b.status.is_empty() { p.status.clone() } else { posts::normalize_status(&b.status, scheduled_at) };
    if !["published", "scheduled", "draft"].contains(&status.as_str()) {
        return json_err(StatusCode::BAD_REQUEST, "invalid status").into_response();
    }
    if b.status.is_empty() {
        status = p.status.clone();
    }
    let visibility = if b.visibility.is_empty() { p.visibility.clone() } else { b.visibility.clone() };
    if !crate::validate::visibility(&visibility).is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "invalid visibility; must be public, unlisted, password, or private").into_response();
    }
    if visibility == "password" && p.password_hash.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "password is required for password-protected posts").into_response();
    }
    // Domain move: null/missing = keep, "" = main, host = verify ownership.
    let mut new_domain = p.domain.clone();
    if let Some(d) = b.domain {
        let dest = ns_of(&d);
        if dest != p.domain {
            if !dest.is_empty() {
                let pool = s.pool.clone();
                let dd = dest.clone();
                let owner = db::blocking(&pool, move |c| Ok::<_, rusqlite::Error>(db::domains::by_host(c, &dd).ok().flatten().map(|x| x.user_id)))
                    .await
                    .unwrap_or(None);
                match owner {
                    None => return json_err(StatusCode::NOT_FOUND, "destination domain not found or not verified").into_response(),
                    Some(o) if o != uid => return json_err(StatusCode::FORBIDDEN, "you do not own the destination domain").into_response(),
                    _ => {}
                }
            }
            new_domain = dest;
        }
    }
    let pool = s.pool.clone();
    let (pid, pslug) = (p.id.clone(), p.slug.clone());
    let (c_content, c_title, c_format, c_status) = (b.content.clone(), title.clone(), format.clone(), status.clone());
    let c_doc = p.builder_doc.clone();
    let c_fonts = p.builder_fonts.clone();
    let moved = if new_domain != p.domain {
        let pool2 = s.pool.clone();
        let nd = new_domain.clone();
        let pid2 = pid.clone();
        db::write(&pool2, move |c| db::posts::move_domain(c, &pid2, &nd)).await.unwrap_or(false)
    } else {
        true
    };
    if !moved {
        return json_err(StatusCode::CONFLICT, "slug already taken in the destination domain").into_response();
    }
    let upd = db::write(&pool, move |c| {
        db::posts::update_content(
            c,
            &pid,
            &db::posts::ContentUpdate { content: &c_content, title: &c_title, format: &c_format, slug: &p.slug, status: &c_status, scheduled_at, expires_at, builder_doc: &c_doc, builder_fonts: &c_fonts },
        )
    })
    .await;
    if upd.is_err() {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "update failed").into_response();
    }
    if visibility != p.visibility {
        let pool = s.pool.clone();
        let (pid2, vis) = (p.id.clone(), visibility.clone());
        let _ = db::write(&pool, move |c| db::posts::update_visibility(c, &pid2, &vis)).await;
    }
    let pool = s.pool.clone();
    match db::blocking(&pool, move |c| db::posts::by_slug(c, &pslug, &new_domain)).await.unwrap_or(None) {
        Some(r) => json_ok(serde_json::json!({"success": true, "post": post_json(&s, &r)})).into_response(),
        None => json_err(StatusCode::INTERNAL_SERVER_ERROR, "update failed").into_response(),
    }
}

async fn v1_delete(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<DomainQuery>,
) -> impl IntoResponse {
    let uid = match api_user(&s, &headers).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    let p = match v1_lookup(&s, &slug, &ns_of(&q.domain), uid).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let pool = s.pool.clone();
    let pid = p.id.clone();
    let ok = db::write(&pool, move |c| db::posts::delete_owned(c, &pid, uid)).await.unwrap_or(false);
    if !ok {
        return json_err(StatusCode::NOT_FOUND, "post not found").into_response();
    }
    json_ok(serde_json::json!({"success": true, "message": "Post deleted successfully"})).into_response()
}

// --- moderation (service token, never user-based) ---

async fn mod_auth(s: &AppState, headers: &HeaderMap) -> Result<(), impl IntoResponse> {
    let token = &s.cfg.moderation_api_token;
    if token.is_empty() {
        return Err(json_err(StatusCode::SERVICE_UNAVAILABLE, "moderation api is disabled"));
    }
    match bearer(headers) {
        Some(b) if ct_eq(&b, token) => Ok(()),
        _ => Err(json_err(StatusCode::UNAUTHORIZED, "invalid moderation token")),
    }
}

fn excerpt(content: &str) -> String {
    let t = crate::markdown::preview(content, 200);
    t.chars().take(200).collect()
}

#[derive(Deserialize, Default)]
struct LimitQuery {
    #[serde(default)]
    limit: i64,
}

fn clamp_limit(raw: i64, def: i64, max: i64) -> i64 {
    if raw <= 0 {
        def
    } else {
        raw.min(max)
    }
}

fn mod_row(s: &AppState, p: &db::posts::PostRow, full: bool) -> serde_json::Value {
    let base = s.cfg.base_url.trim_end_matches('/');
    let public_url = if p.domain.is_empty() { format!("{base}/{}", p.slug) } else { format!("https://{}/{}", p.domain, p.slug) };
    let mut v = serde_json::json!({
        "id": p.id, "slug": p.slug, "title": p.title,
        "format": p.format, "status": p.status, "visibility": p.visibility,
        "moderation_status": p.moderation_status, "domain": p.domain,
        "view_count": p.view_count, "public_url": public_url,
        "detail_url": format!("{base}/api/v1/moderation/posts/{}", p.id),
        "created_at": p.created_at, "updated_at": p.updated_at,
    });
    if full {
        v["content"] = serde_json::Value::String(p.content.clone());
        v["description"] = serde_json::Value::String(p.description.clone());
        v["thumbnail"] = serde_json::Value::String(p.thumbnail.clone());
    } else {
        v["excerpt"] = serde_json::Value::String(excerpt(&p.content));
    }
    v
}

async fn mod_list(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<LimitQuery>,
) -> impl IntoResponse {
    if let Err(e) = mod_auth(&s, &headers).await {
        return e.into_response();
    }
    let limit = clamp_limit(q.limit, 50, 100);
    let pool = s.pool.clone();
    // +1 trick: has_more without a second query.
    let rows = db::blocking(&pool, move |c| db::posts::list_pending_moderation(c, limit + 1))
        .await
        .unwrap_or_default();
    let has_more = rows.len() as i64 > limit;
    let posts: Vec<_> = rows.into_iter().take(limit as usize).map(|p| mod_row(&s, &p, false)).collect();
    let n = posts.len();
    json_ok(serde_json::json!({"success": true, "posts": posts, "count": n, "has_more": has_more})).into_response()
}

async fn mod_all(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<LimitQuery>,
) -> impl IntoResponse {
    if let Err(e) = mod_auth(&s, &headers).await {
        return e.into_response();
    }
    let limit = clamp_limit(q.limit, 1000, 5000);
    let pool = s.pool.clone();
    let rows = db::blocking(&pool, move |c| db::posts::list_all(c, limit)).await.unwrap_or_default();
    let base = s.cfg.base_url.trim_end_matches('/').to_string();
    let posts: Vec<_> = rows
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id, "slug": p.slug, "title": p.title,
                "moderation_status": p.moderation_status, "domain": p.domain,
                "public_url": if p.domain.is_empty() { format!("{base}/{}", p.slug) } else { format!("https://{}/{}", p.domain, p.slug) },
            })
        })
        .collect();
    let n = posts.len();
    json_ok(serde_json::json!({"success": true, "posts": posts, "count": n})).into_response()
}

async fn mod_get(State(s): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> impl IntoResponse {
    if let Err(e) = mod_auth(&s, &headers).await {
        return e.into_response();
    };
    let pool = s.pool.clone();
    match db::blocking(&pool, move |c| db::posts::by_id(c, &id)).await.unwrap_or(None) {
        Some(p) => json_ok(serde_json::json!({"success": true, "post": mod_row(&s, &p, true)})).into_response(),
        None => json_err(StatusCode::NOT_FOUND, "post not found").into_response(),
    }
}

async fn mod_get_by_slug(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<DomainQuery>,
) -> impl IntoResponse {
    if let Err(e) = mod_auth(&s, &headers).await {
        return e.into_response();
    };
    let pool = s.pool.clone();
    let (sg, dm) = (slug.clone(), ns_of(&q.domain));
    match db::blocking(&pool, move |c| db::posts::by_slug(c, &sg, &dm)).await.unwrap_or(None) {
        Some(p) => json_ok(serde_json::json!({"success": true, "post": mod_row(&s, &p, true)})).into_response(),
        None => json_err(StatusCode::NOT_FOUND, "post not found").into_response(),
    }
}

async fn mod_verify(State(s): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> impl IntoResponse {
    if let Err(e) = mod_auth(&s, &headers).await {
        return e.into_response();
    };
    let pool = s.pool.clone();
    let iid = id.clone();
    let idc = id.clone();
    let n = db::write(&pool, move |c| {
        let exists: i64 = c.query_row("SELECT COUNT(*) FROM posts WHERE id=?", [&iid], |r| r.get(0))?;
        if exists == 0 {
            return Ok::<_, rusqlite::Error>(false);
        }
        db::posts::verify(c, &idc)?;
        Ok(true)
    })
    .await
    .unwrap_or(false);
    if !n {
        return json_err(StatusCode::NOT_FOUND, "post not found").into_response();
    }
    crate::audit::log(&s.cfg.db_path, "moderation_verify", &id, "moderation", "", "");
    json_ok(serde_json::json!({"success": true, "message": "Post verified"})).into_response()
}

#[derive(Deserialize, Default)]
struct ModDeleteBody {
    #[serde(default)]
    reason: String,
}

async fn mod_delete(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<axum::Json<ModDeleteBody>>,
) -> impl IntoResponse {
    if let Err(e) = mod_auth(&s, &headers).await {
        return e.into_response();
    };
    let pool = s.pool.clone();
    let iid = id.clone();
    let n = db::write(&pool, move |c| Ok::<_, rusqlite::Error>(c.execute("DELETE FROM posts WHERE id=?", [&iid]).unwrap_or(0)))
        .await
        .unwrap_or(0);
    if n == 0 {
        return json_err(StatusCode::NOT_FOUND, "post not found").into_response();
    }
    let reason = body.map(|b| b.reason.clone()).unwrap_or_default();
    crate::audit::log(&s.cfg.db_path, "moderation_delete", format!("{id} {reason}").trim(), "moderation", "", "");
    json_ok(serde_json::json!({"success": true, "message": "Post deleted successfully"})).into_response()
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use axum::http::StatusCode;

    async fn v1(t: &mut testsupport::T, method: &str, uri: &str, key: &str, body: Option<&str>) -> (StatusCode, String) {
        use axum::body::Body;
        use tower::ServiceExt;
        let req = axum::http::Request::builder()
            .uri(uri)
            .method(method)
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {key}"))
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.unwrap_or("").to_string()))
            .unwrap();
        let resp = t.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Register a user (no login needed — v1 is Bearer-only) and mint a key.
    async fn mkkey(t: &mut testsupport::T, email: &str, ch: char) -> String {
        let form = format!("email={email}&password=password123");
        let (s, _, _) = t.post("/register", &form).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let uid: i64 = testsupport::q(&t.state, &format!("SELECT id FROM users WHERE email='{email}'")).await;
        let key = format!("slugpost_{}", ch.to_string().repeat(48));
        let hash = crate::auth::token::hash_token(&key);
        let pool = t.state.pool.clone();
        crate::db::write(&pool, move |c| crate::db::users::set_api_key_hash(c, uid, &hash)).await.unwrap();
        // fresh jar: sessions must not leak between users (Bearer-only anyway)
        key
    }

    #[tokio::test]
    async fn v1_auth_and_crud() {
        let mut t = testsupport::T::new(true);
        let (s, b) = v1(&mut t, "GET", "/api/v1/posts", "nope", None).await;
        assert!(s == StatusCode::UNAUTHORIZED && b.contains("authentication required"), "{b}");
        let key = mkkey(&mut t, "v1@t.id", 'a').await;
        let (s, b) = v1(&mut t, "GET", "/api/v1/posts", &key, None).await;
        assert!(s == StatusCode::OK && b.contains("\"count\":0"), "{b}");
        // create (auto slug from h1)
        let (s, b) = v1(&mut t, "POST", "/api/v1/posts", &key, Some("{\"content\":\"# API Post\\n\\nbody\",\"format\":\"markdown\"}")).await;
        assert!(s == StatusCode::CREATED && b.contains("api-post"), "{s} {b}");
        let (s, b) = v1(&mut t, "GET", "/api/v1/posts", &key, None).await;
        assert!(s == StatusCode::OK && b.contains("\"count\":1") && b.contains("api-post"), "{b}");
        let (s, b) = v1(&mut t, "GET", "/api/v1/posts/api-post", &key, None).await;
        assert!(s == StatusCode::OK && b.contains("api-post"), "{b}");
        let (s, b) = v1(&mut t, "PUT", "/api/v1/posts/api-post", &key, Some("{\"content\":\"# API Post\\n\\nupdated\"}")).await;
        assert!(s == StatusCode::OK && b.contains("updated"), "{b}");
        let (s, _) = v1(&mut t, "DELETE", "/api/v1/posts/api-post", &key, None).await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = v1(&mut t, "GET", "/api/v1/posts/api-post", &key, None).await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("not found"), "{b}");
    }

    #[tokio::test]
    async fn v1_isolation_and_domain_scope() {
        let mut t = testsupport::T::new(true);
        let k1 = mkkey(&mut t, "iso1@t.id", 'a').await;
        let k2 = mkkey(&mut t, "iso2@t.id", 'b').await;
        let (s, _) = v1(&mut t, "POST", "/api/v1/posts", &k1, Some("{\"content\":\"# Mine\\n\\nx\",\"slug\":\"mine\",\"format\":\"markdown\"}")).await;
        assert_eq!(s, StatusCode::CREATED);
        // other user cannot see it (404, not 403 — no existence leak)
        let (s, b) = v1(&mut t, "GET", "/api/v1/posts/mine", &k2, None).await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("not found"), "{b}");
        // unknown domain namespace 404s
        let (s, b) = v1(&mut t, "GET", "/api/v1/posts/mine?domain=nope.example", &k1, None).await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("not found"), "{b}");
        // bad bearer shape rejected
        let (s, _) = v1(&mut t, "GET", "/api/v1/posts", "Bearer nope", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn moderation_guards() {
        let mut t = testsupport::T::new(true);
        // disabled without token (test config has none)
        let (s, b) = v1(&mut t, "GET", "/api/v1/moderation/posts", "anything", None).await;
        assert!(s == StatusCode::SERVICE_UNAVAILABLE && b.contains("disabled"), "{b}");
    }

    #[tokio::test]
    async fn moderation_flow_with_token() {
        let mut t = testsupport::T::new(true);
        let key = mkkey(&mut t, "mod@t.id", 'c').await;
        let (s, _) = v1(&mut t, "POST", "/api/v1/posts", &key, Some("{\"content\":\"# Flag Me\\n\\nx\",\"slug\":\"flag-me\",\"format\":\"markdown\"}")).await;
        assert_eq!(s, StatusCode::CREATED);
        // enable the service token on this state's config
        {
            let mut cfg = (*t.state.cfg).clone();
            cfg.moderation_api_token = "test-moderation-token".into();
            t.state.cfg = std::sync::Arc::new(cfg);
            t.app = super::super::router(t.state.clone());
        }
        let pid: String = testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='flag-me'").await;
        let (s, b) = v1(&mut t, "GET", "/api/v1/moderation/posts", "test-moderation-token", None).await;
        assert!(s == StatusCode::OK && b.contains("flag-me"), "{b}");
        let (s, b) = v1(&mut t, "GET", &format!("/api/v1/moderation/posts/{pid}"), "test-moderation-token", None).await;
        assert!(s == StatusCode::OK && b.contains("Flag Me"), "{b}");
        let (s, _) = v1(&mut t, "POST", &format!("/api/v1/moderation/posts/{pid}/verify"), "test-moderation-token", None).await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = v1(&mut t, "GET", "/api/v1/moderation/posts", "test-moderation-token", None).await;
        assert!(s == StatusCode::OK && !b.contains("flag-me"), "{b}");
        // bad token rejected
        let (s, _) = v1(&mut t, "GET", "/api/v1/moderation/all", "wrong", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, b) = v1(&mut t, "GET", "/api/v1/moderation/all", "test-moderation-token", None).await;
        assert!(s == StatusCode::OK && b.contains("flag-me"), "{b}");
        let (s, _) = v1(&mut t, "DELETE", &format!("/api/v1/moderation/posts/{pid}"), "test-moderation-token", Some("{}")).await;
        assert_eq!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn v1_visibility_flip() {
        let mut t = testsupport::T::new(true);
        let key = mkkey(&mut t, "visflip@t.id", 'v').await;
        let (s, b) = v1(&mut t, "POST", "/api/v1/posts", &key, Some("{\"content\":\"# Prev\\n\\nx\",\"slug\":\"prev-test\",\"format\":\"markdown\",\"visibility\":\"unlisted\"}")).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        assert!(b.contains("\"visibility\":\"unlisted\""), "{b}");
        // Flip preview -> final in place, same slug.
        let (s, b) = v1(&mut t, "PUT", "/api/v1/posts/prev-test", &key, Some("{\"content\":\"# Prev\\n\\ny\",\"visibility\":\"public\"}")).await;
        assert!(s == StatusCode::OK && b.contains("\"visibility\":\"public\""), "{s} {b}");
        // Invalid visibility and password-without-password are rejected.
        let (s, _) = v1(&mut t, "PUT", "/api/v1/posts/prev-test", &key, Some("{\"content\":\"x\",\"visibility\":\"nope\"}")).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, b) = v1(&mut t, "PUT", "/api/v1/posts/prev-test", &key, Some("{\"content\":\"x\",\"visibility\":\"password\"}")).await;
        assert!(s == StatusCode::BAD_REQUEST && b.contains("password is required"), "{s} {b}");
    }

    #[tokio::test]
    async fn v1_multipart_create_and_flip() {
        use axum::body::Body;
        use tower::ServiceExt;
        let mut t = testsupport::T::new(true);
        let key = mkkey(&mut t, "mp@t.id", 'm').await;
        let mp = |fields: &[(&str, &str)], file_name: &str, file_body: &str| -> String {
            let mut b = String::new();
            for (n, v) in fields {
                b.push_str(&format!("--XBOUND\r\nContent-Disposition: form-data; name=\"{n}\"\r\n\r\n{v}\r\n"));
            }
            b.push_str(&format!(
                "--XBOUND\r\nContent-Disposition: form-data; name=\"content\"; filename=\"{file_name}\"\r\nContent-Type: text/html\r\n\r\n{file_body}\r\n--XBOUND--\r\n"
            ));
            b
        };
        let body = mp(
            &[("slug", "mp-post"), ("format", "html"), ("title", "MP Post"), ("visibility", "unlisted")],
            "index.html",
            "<h1>MP Post</h1>\n<p>via curl</p>",
        );
        let req = axum::http::Request::builder()
            .uri("/api/v1/posts")
            .method("POST")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {key}"))
            .header(axum::http::header::CONTENT_TYPE, "multipart/form-data; boundary=XBOUND")
            .body(Body::from(body))
            .unwrap();
        let resp = t.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        let b = String::from_utf8_lossy(&bytes).into_owned();
        assert!(b.contains("\"visibility\":\"unlisted\"") && b.contains("mp-post"), "{b}");
        // Flip preview -> public over multipart PUT, same slug.
        let body = mp(&[("visibility", "public")], "index.html", "<h1>MP Post</h1>\n<p>final</p>");
        let req = axum::http::Request::builder()
            .uri("/api/v1/posts/mp-post")
            .method("PUT")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {key}"))
            .header(axum::http::header::CONTENT_TYPE, "multipart/form-data; boundary=XBOUND")
            .body(Body::from(body))
            .unwrap();
        let resp = t.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        let b = String::from_utf8_lossy(&bytes).into_owned();
        assert!(b.contains("\"visibility\":\"public\"") && b.contains("final"), "{b}");
    }

    #[tokio::test]
    async fn v1_quarantined_invisible_to_owner() {
        let mut t = testsupport::T::new(true);
        let key = mkkey(&mut t, "qv1@t.id", 'q').await;
        let (s, _) = v1(&mut t, "POST", "/api/v1/posts", &key, Some("{\"content\":\"# Mine\\n\\nx\",\"slug\":\"mine-q\",\"format\":\"markdown\"}")).await;
        assert_eq!(s, StatusCode::CREATED);
        let pid: String = testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='mine-q'").await;
        // Sanity: the owner reads their own post while pending.
        let (s, _) = v1(&mut t, "GET", "/api/v1/posts/mine-q", &key, None).await;
        assert_eq!(s, StatusCode::OK);
        // Quarantine (as the worker would): owner API 404s — no bypass
        // around the review queue via key, update, or delete.
        let pool = t.state.pool.clone();
        crate::db::write(&pool, move |c| crate::db::posts::set_verdict(c, &pid, "quarantined", "spam", "x"))
            .await
            .unwrap();
        let (s, b) = v1(&mut t, "GET", "/api/v1/posts/mine-q", &key, None).await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("not found"), "{b}");
        let (s, b) = v1(&mut t, "PUT", "/api/v1/posts/mine-q", &key, Some("{\"content\":\"# Mine\\n\\nchanged\"}")).await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("not found"), "{b}");
        let (s, _) = v1(&mut t, "DELETE", "/api/v1/posts/mine-q", &key, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
}
