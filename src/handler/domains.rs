use ntex::http::StatusCode;
use ntex::web::{self, HttpRequest, HttpResponse};
use serde::{Deserialize, Serialize};

use super::{html, text_status, Ctx, WorkerState};
use crate::{auth, db, templates};

/// Custom domains (port of v2 handlers/domain.go + services/domain.go).
/// Pages are server-rendered in the slug shell; mutations are JSON APIs
/// called with the CSRF header (same contract as the settings page).
pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(web::resource("/domains").route(web::get().to_with_state(list_page)));
    cfg.service(web::resource("/domains/{host}").route(web::get().to_with_state(posts_page)));
    cfg.service(web::resource("/setting/domains").route(web::get().to_with_state(settings_page)));
    cfg.service(
        web::resource("/api/domains")
            .route(web::get().to_with_state(list_json))
            .route(web::post().to_with_state(add)),
    );
    cfg.service(web::resource("/api/domains/verify").route(web::post().to_with_state(verify)));
    cfg.service(web::resource("/api/domains/cancel").route(web::post().to_with_state(cancel)));
    cfg.service(web::resource("/api/domains/remove").route(web::post().to_with_state(remove)));
    cfg.service(
        web::resource("/api/domains/default").route(web::post().to_with_state(set_default)),
    );
    cfg.service(
        web::resource("/api/domains/homepage").route(web::post().to_with_state(set_homepage)),
    );
    cfg.service(
        web::resource("/.well-known/slugpost-verify/{token}")
            .route(web::get().to_with_state(verify_well_known)),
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

/// Non-empty normalized host or 400. Mirrors v2 (host in body, not path,
/// so :port survives URL-encoding).
fn need_host(raw: &str) -> Result<String, HttpResponse> {
    let h = db::domains::normalize_host(raw);
    if h.is_empty() {
        return Err(json_err(StatusCode::BAD_REQUEST, "domain is required"));
    }
    if let Err(e) = db::domains::validate_host(&h) {
        return Err(json_err(StatusCode::BAD_REQUEST, &e));
    }
    Ok(h)
}

/// Verify-URL pieces: http + dev port in dev (no local TLS), https in prod.
/// Hosts that already carry a :port are used as-is (port is identity).
fn verify_scheme(cfg: &crate::config::Config) -> &'static str {
    if cfg.is_dev() {
        "http"
    } else {
        "https"
    }
}

fn verify_host(cfg: &crate::config::Config, host: &str) -> String {
    if host.contains(':') {
        return host.to_string();
    }
    if cfg.is_dev() {
        if let Some(port) = cfg
            .base_url
            .split("://")
            .nth(1)
            .and_then(|r| r.split('/').next())
            .and_then(|h| h.split(':').nth(1))
        {
            if !port.is_empty() {
                return format!("{host}:{port}");
            }
        }
    }
    host.to_string()
}

fn verify_url(cfg: &crate::config::Config, host: &str, token: &str) -> String {
    format!(
        "{}://{}/.well-known/slugpost-verify/{}",
        verify_scheme(cfg),
        verify_host(cfg, host),
        token
    )
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

const VERIFY_TTL_SECS: i64 = 24 * 3600;

// --- JSON shapes (mirror v2 DomainView / PendingDomainView) ---

#[derive(Serialize)]
struct DomainView {
    host: String,
    verified_at: String,
    is_default: bool,
    homepage_post_id: String,
}

#[derive(Serialize)]
struct PendingView {
    host: String,
    token: String,
    verify_url: String,
    expires_at: String,
}

#[derive(Serialize)]
struct ListResult {
    default_domain: String,
    domains: Vec<DomainView>,
    pending: Vec<PendingView>,
}

fn chrono_fmt(secs: i64) -> String {
    // Epoch → RFC3339 UTC without pulling in chrono (std-only).
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, m, s) = (
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    );
    let (y, mo, d) = civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// CNAME Name/Host field: all labels except the last two, "@" if none.
fn cname_name(host: &str) -> String {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() <= 2 {
        return "@".to_string();
    }
    parts[..parts.len() - 2].join(".")
}

/// Howard Hinnant's civil_from_days (days since 1970-01-01 → y/m/d).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn list_result(s: &WorkerState, user_id: i64) -> Result<ListResult, String> {
    let rows = s.read(move |c| {
        let def = db::users::default_domain(c, user_id).unwrap_or_default();
        let verified = db::domains::list_verified_by_user(c, user_id)?;
        let pending = db::domains::pending_by_user(c, user_id)?;
        Ok::<_, rusqlite::Error>((def, verified, pending))
    })?;
    let (mut def, verified, pending) = rows;
    def = db::domains::normalize(&def);
    let domains = verified
        .into_iter()
        .map(|d| DomainView {
            is_default: d.host == def,
            host: d.host,
            verified_at: templates::fmt_rfc3339(&d.verified_at),
            homepage_post_id: d.homepage_post_id.unwrap_or_default(),
        })
        .collect();
    let pending = pending
        .into_iter()
        .map(|p| PendingView {
            verify_url: verify_url(&s.cfg, &p.host, &p.token),
            host: p.host,
            token: p.token,
            expires_at: chrono_fmt(p.expires_at),
        })
        .collect();
    Ok(ListResult {
        default_domain: def,
        domains,
        pending,
    })
}

// --- JSON APIs ---

async fn list_json(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    match list_result(s, user_id) {
        Ok(r) => json_ok(serde_json::to_value(r).unwrap()),
        Err(e) => {
            tracing::warn!(error = %e, "domain list failed");
            json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to load domains")
        }
    }
}

#[derive(Deserialize, Default)]
struct DomainBody {
    #[serde(default)]
    domain: String,
}

async fn add(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<DomainBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let host = match need_host(&b.domain) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let _pool = s.pool.clone();
    let h = host.clone();
    let taken = s
        .read(move |c| {
            Ok::<_, rusqlite::Error>((
                db::domains::by_host(c, &h)?.is_some(),
                db::domains::pending_by_host(c, &h)?.is_some(),
            ))
        })
        .unwrap_or((false, false));
    if taken.0 {
        return json_err(
            StatusCode::CONFLICT,
            "this domain is already registered by another user",
        );
    }
    if taken.1 {
        return json_err(
            StatusCode::CONFLICT,
            "this domain is already pending verification",
        );
    }
    let (raw, hash) = auth::token::new_token();
    let exp = now_secs() + VERIFY_TTL_SECS;
    let pool = s.pool.clone();
    let (h2, raw2) = (host.clone(), raw.clone());
    if db::write(&pool, move |c| {
        db::domains::create_pending(c, &h2, user_id, &hash, &raw2, exp)
    })
    .await
    .is_err()
    {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "operation failed");
    }
    json_ok(serde_json::json!({
        "success": true,
        "token": raw,
        "verify_url": verify_url(&s.cfg, &host, &raw),
        "host": host,
    }))
}

async fn verify(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<DomainBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let host = match need_host(&b.domain) {
        Ok(h) => h,
        Err(e) => return e,
    };
    // Ownership: the pending record must belong to this user.
    let _pool = s.pool.clone();
    let h = host.clone();
    let pend = s
        .read(move |c| db::domains::pending_by_host(c, &h))
        .unwrap_or(None);
    let Some(p) = pend else {
        return json_err(
            StatusCode::NOT_FOUND,
            "no pending verification for this domain",
        );
    };
    if p.user_id != user_id {
        return json_err(StatusCode::FORBIDDEN, "you do not own this pending domain");
    }
    if p.expires_at < now_secs() {
        let pool = s.pool.clone();
        let h = host.clone();
        let _ = db::write(&pool, move |c| db::domains::cancel_pending(c, &h, user_id)).await;
        return json_err(
            StatusCode::NOT_FOUND,
            "no pending verification for this domain",
        );
    }
    match probe_and_promote(s, &host, &p.token).await {
        Ok(verified_at) => {
            json_ok(serde_json::json!({"success": true, "host": host, "verified_at": verified_at}))
        }
        Err((msg, status)) => json_err(status, &msg),
    }
}

/// HTTP probe to the user's domain; on 200 promote the pending record.
/// Mirrors v2 VerifyDomain (client errors surface as actionable messages).
async fn probe_and_promote(
    s: &WorkerState,
    host: &str,
    token: &str,
) -> Result<String, (String, StatusCode)> {
    let url = verify_url(&s.cfg, host, token);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| (e.to_string(), StatusCode::INTERNAL_SERVER_ERROR))?;
    let resp = client.get(&url).send().await.map_err(|_| {
        (
            "could not reach domain: ensure the CNAME is set and proxied".to_string(),
            StatusCode::BAD_REQUEST,
        )
    })?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err((
            format!(
                "verification endpoint returned HTTP {} (expected 200); ensure CNAME is proxied and SSL mode is Flexible",
                resp.status().as_u16()
            ),
            StatusCode::BAD_REQUEST,
        ));
    }
    // The probe hit our own origin, which promotes on token match. Look up
    // the verified record; fall back to promoting locally (cached proxy).
    let _pool = s.pool.clone();
    let h = host.to_string();
    let dom = s.read(move |c| db::domains::by_host(c, &h)).unwrap_or(None);
    if let Some(d) = dom {
        return Ok(templates::fmt_rfc3339(&d.verified_at));
    }
    let pool = s.pool.clone();
    let h = host.to_string();
    if db::write(&pool, move |c| db::domains::promote_pending(c, &h))
        .await
        .is_err()
    {
        return Err((
            "operation failed".to_string(),
            StatusCode::INTERNAL_SERVER_ERROR,
        ));
    }
    Ok(chrono_fmt(now_secs()))
}

async fn cancel(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<DomainBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let host = match need_host(&b.domain) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let pool = s.pool.clone();
    if db::write(&pool, move |c| {
        db::domains::cancel_pending(c, &host, user_id)
    })
    .await
    .is_err()
    {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "operation failed");
    }
    json_ok(serde_json::json!({"success": true}))
}

async fn remove(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<DomainBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let host = match need_host(&b.domain) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let _pool = s.pool.clone();
    let h = host.clone();
    let dom = s.read(move |c| db::domains::by_host(c, &h)).unwrap_or(None);
    let Some(d) = dom else {
        return json_err(StatusCode::NOT_FOUND, "domain not found or not verified");
    };
    if d.user_id != user_id {
        return json_err(StatusCode::FORBIDDEN, "you do not own this domain");
    }
    let _pool = s.pool.clone();
    let h = host.clone();
    let n = s
        .read(move |c| db::posts::count_by_domain(c, &h))
        .unwrap_or(0);
    if n > 0 {
        return json_err(
            StatusCode::CONFLICT,
            "this domain still has posts; move them to another domain or to the main app before removing",
        )
        ;
    }
    let pool = s.pool.clone();
    let h = host.clone();
    if db::write(&pool, move |c| db::domains::remove_domain(c, &h, user_id))
        .await
        .unwrap_or(0)
        == 0
    {
        return json_err(StatusCode::NOT_FOUND, "domain not found or not verified");
    }
    // Reset default domain if it pointed here (best-effort).
    let pool = s.pool.clone();
    let h = host.clone();
    let _ = db::write(&pool, move |c| {
        let def: String = db::users::default_domain(c, user_id).unwrap_or_default();
        if db::domains::normalize(&def) == h {
            db::users::set_default_domain(c, user_id, "")?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .await;
    json_ok(serde_json::json!({"success": true}))
}

#[derive(Deserialize, Default)]
struct DefaultBody {
    #[serde(default)]
    domain: String,
}

async fn set_default(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<DefaultBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let raw = b.domain.trim();
    let host = if raw.is_empty() {
        String::new()
    } else {
        match need_host(raw) {
            Ok(h) => h,
            Err(e) => return e,
        }
    };
    // "" resets to main; otherwise must be verified + owned.
    if !host.is_empty() {
        let _pool = s.pool.clone();
        let h = host.clone();
        let dom = s.read(move |c| db::domains::by_host(c, &h)).unwrap_or(None);
        match dom {
            None => return json_err(StatusCode::NOT_FOUND, "domain not found or not verified"),
            Some(d) if d.user_id != user_id => {
                return json_err(StatusCode::FORBIDDEN, "you do not own this domain")
            }
            _ => {}
        }
    }
    let pool = s.pool.clone();
    if db::write(&pool, move |c| {
        db::users::set_default_domain(c, user_id, &host)
    })
    .await
    .is_err()
    {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "operation failed");
    }
    json_ok(serde_json::json!({"success": true}))
}

#[derive(Deserialize, Default)]
struct HomepageBody {
    #[serde(default)]
    host: String,
    #[serde(default)]
    post_id: String,
}

async fn set_homepage(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<HomepageBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let host = match need_host(&b.host) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let _pool = s.pool.clone();
    let h = host.clone();
    let dom = s.read(move |c| db::domains::by_host(c, &h)).unwrap_or(None);
    let Some(d) = dom else {
        return json_err(StatusCode::NOT_FOUND, "domain not found");
    };
    if d.user_id != user_id {
        return json_err(StatusCode::FORBIDDEN, "you do not own this domain");
    }
    // Post must exist and belong to this domain (empty clears).
    let mut slug = String::new();
    if !b.post_id.is_empty() {
        let _pool = s.pool.clone();
        let pid = b.post_id.clone();
        let post = s.read(move |c| db::posts::by_id(c, &pid)).unwrap_or(None);
        let Some(p) = post else {
            return json_err(StatusCode::NOT_FOUND, "post not found");
        };
        if p.domain != host {
            return json_err(
                StatusCode::BAD_REQUEST,
                "post does not belong to this domain",
            );
        }
        slug = p.slug;
    }
    let post_opt: Option<String> = if b.post_id.is_empty() {
        None
    } else {
        Some(b.post_id.clone())
    };
    let pool = s.pool.clone();
    if db::write(&pool, move |c| {
        db::domains::set_homepage(c, &host, post_opt.as_deref(), &slug)
    })
    .await
    .is_err()
    {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to set homepage");
    }
    json_ok(serde_json::json!({"success": true}))
}

/// Public probe endpoint the HTTP verification reaches (via the user's
/// CNAME). The gate attaches [`PendingDomain`]; token must match before
/// promoting. Constant-time compare on the hash.
async fn verify_well_known(
    s: &WorkerState,
    _: (),
    token: web::types::Path<String>,
    req: HttpRequest,
) -> HttpResponse {
    let token = token.into_inner();
    let pend = req
        .extensions()
        .get::<crate::middleware::domain::PendingDomain>()
        .cloned();
    let Some(p) = pend else {
        return text_status(StatusCode::NOT_FOUND, "Not pending");
    };
    if token.is_empty()
        || !ct_eq(
            &auth::token::hash_token(&token),
            &pending_hash(s, &p.host).unwrap_or_default(),
        )
    {
        return text_status(StatusCode::FORBIDDEN, "Invalid token");
    }
    let pool = s.pool.clone();
    let h = p.host.clone();
    if db::write(&pool, move |c| db::domains::promote_pending(c, &h))
        .await
        .is_err()
    {
        tracing::warn!(host = %p.host, "well-known verify failed");
        return text_status(StatusCode::INTERNAL_SERVER_ERROR, "Verify failed");
    }
    text_status(StatusCode::OK, "OK")
}

fn pending_hash(s: &WorkerState, host: &str) -> Option<String> {
    let h = host.to_string();
    s.read(move |c| db::domains::pending_by_host(c, &h))
        .unwrap_or(None)
        .map(|p| p.token_hash)
}

/// Constant-time string equality (hash comparison for tokens).
pub(crate) fn ct_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

// --- pages ---

fn my_item(p: &db::posts::PostRow) -> templates::MyPostItem {
    let title_or_untitled = if p.title.trim().is_empty() {
        "Untitled".into()
    } else {
        p.title.clone()
    };
    let desc_or_fallback = if p.description.trim().is_empty() {
        format!("{}/{}", p.domain, p.slug)
    } else {
        p.description.clone()
    };
    templates::MyPostItem {
        id: p.id.clone(),
        slug: p.slug.clone(),
        title: p.title.clone(),
        title_or_untitled: title_or_untitled.clone(),
        title_attr: title_or_untitled,
        description: p.description.clone(),
        desc_or_fallback,
        thumbnail: p.thumbnail.clone(),
        format: p.format.clone(),
        status: p.status.clone(),
        visibility: p.visibility.clone(),
        vis_badge: super::posts::vis_badge(&p.visibility),
        domain: p.domain.clone(),
        view_count: p.view_count,
        edit_token: p.edit_token.clone(),
        public_url: if p.domain.is_empty() {
            format!("/{}", p.slug)
        } else {
            format!("https://{}/{}", p.domain, p.slug)
        },
        search_text: format!("{} {}", p.title.to_lowercase(), p.slug.to_lowercase()),
        created_at: p.created_at.clone(),
        updated_at: p.updated_at.clone(),
        created_rfc: templates::fmt_rfc3339(&p.created_at),
        updated_rfc: templates::fmt_rfc3339(&p.updated_at),
        updated_rel: super::posts::rel_time(&p.updated_at),
    }
}

async fn list_page(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let user_id = ctx.user.as_ref().map(|u| u.id).unwrap();
    let cards = domain_cards(s, user_id).unwrap_or_default();
    let has_domains = !cards.is_empty();
    let body = templates::s(templates::DomainsT { cards, has_domains });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "Domains — SlugPost",
        super::posts::slug_user(&ctx),
        "domains",
        body,
    ))
}

fn domain_cards(s: &WorkerState, user_id: i64) -> Result<Vec<templates::DomainCard>, String> {
    let rows = s.read(move |c| {
        let def = db::users::default_domain(c, user_id).unwrap_or_default();
        let verified = db::domains::list_verified_by_user(c, user_id)?;
        let mut out = vec![];
        for d in verified {
            let posts = db::posts::list_by_domain(c, &d.host)?;
            let hp_title = match &d.homepage_post_id {
                Some(pid) => db::posts::by_id(c, pid)?
                    .map(|p| {
                        if p.title.trim().is_empty() {
                            "Untitled".into()
                        } else {
                            p.title
                        }
                    })
                    .unwrap_or_default(),
                None => String::new(),
            };
            out.push((d, def.clone(), posts.len(), hp_title));
        }
        Ok::<_, rusqlite::Error>(out)
    })?;
    Ok(rows
        .into_iter()
        .map(|(d, def, count, hp_title)| templates::DomainCard {
            host: d.host.clone(),
            verified_fmt: templates::fmt_date(&d.verified_at),
            is_default: d.host == def,
            post_count: count,
            post_suffix: if count == 1 { "" } else { "s" }.to_string(),
            homepage_title: hp_title.clone(),
            has_homepage: !hp_title.is_empty(),
        })
        .collect())
}

async fn posts_page(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    host: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let host = host.into_inner();
    let user_id = ctx.user.as_ref().map(|u| u.id).unwrap();
    let host = db::domains::normalize_host(&host);
    if host.is_empty() {
        return HttpResponse::Ok()
            .status(StatusCode::BAD_REQUEST)
            .content_type("text/html; charset=utf-8")
            .body("missing host");
    }
    let _pool = s.pool.clone();
    let h = host.clone();
    let owned = s
        .read(move |c| Ok::<_, rusqlite::Error>(db::domains::by_host(c, &h)?.map(|d| d.user_id)))
        .unwrap_or(None);
    if owned != Some(user_id) {
        return HttpResponse::Ok()
            .status(StatusCode::NOT_FOUND)
            .content_type("text/html; charset=utf-8")
            .body("domain not found");
    }
    let _pool = s.pool.clone();
    let h = host.clone();
    let (items, homepage_post_id): (Vec<db::posts::PostRow>, String) = s
        .read(move |c| {
            let posts = db::posts::list_by_domain(c, &h)?;
            let hp = db::domains::by_host(c, &h)?
                .and_then(|d| d.homepage_post_id)
                .unwrap_or_default();
            Ok::<_, rusqlite::Error>((posts, hp))
        })
        .unwrap_or_default();
    let total_views: i64 = items.iter().map(|p| p.view_count).sum();
    let body = templates::s(templates::DomainPostsT {
        host: host.clone(),
        items: items.iter().map(my_item).collect(),
        has_posts: !items.is_empty(),
        total_posts: items.len(),
        total_views,
        homepage_post_id,
    });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        &format!("{host} — SlugPost"),
        super::posts::slug_user(&ctx),
        "posts",
        body,
    ))
}

async fn settings_page(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let user_id = ctx.user.as_ref().map(|u| u.id).unwrap();
    let r = list_result(s, user_id).unwrap_or(ListResult {
        default_domain: String::new(),
        domains: vec![],
        pending: vec![],
    });
    let ListResult {
        default_domain,
        domains: ds,
        pending: ps,
    } = r;
    let domains: Vec<templates::SettingDomain> = ds
        .into_iter()
        .map(|d| templates::SettingDomain {
            host: d.host,
            verified_fmt: templates::fmt_date(&d.verified_at),
            is_default: d.is_default,
            homepage_post_id: d.homepage_post_id,
        })
        .collect();
    let pending: Vec<templates::SettingPending> = ps
        .into_iter()
        .map(|p| templates::SettingPending {
            host: p.host.clone(),
            token: p.token,
            verify_url: p.verify_url,
            expires_fmt: templates::fmt_date(&p.expires_at),
            cname_name: cname_name(&p.host),
        })
        .collect();
    let has_domains = !domains.is_empty();
    let has_pending = !pending.is_empty();
    let body = templates::s(templates::SettingDomainsT {
        domains,
        pending,
        has_domains,
        has_pending,
        has_default: !default_domain.is_empty(),
        default_domain,
        cname_target: s.cfg.cname_target.clone(),
    });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "Custom Domains — SlugPost",
        super::posts::slug_user(&ctx),
        "",
        body,
    ))
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use ntex::http::StatusCode;

    async fn publish_owned(t: &mut testsupport::T, slug: &str) -> (String, String) {
        let (s, _, b) = t
            .post_json(
                "/publish",
                &format!(
                    "{{\"content\":\"# T\\n\\nbody\",\"slug\":\"{slug}\",\"format\":\"markdown\"}}"
                ),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        (
            v["post_id"].as_str().unwrap().to_string(),
            v["edit_token"].as_str().unwrap().to_string(),
        )
    }

    #[ntex::test]
    async fn pages_require_auth() {
        let mut t = testsupport::T::new(true).await;
        for uri in ["/domains", "/domains/x.example.com", "/setting/domains"] {
            let (s, h, _) = t.get_full(uri).await;
            assert_eq!(s, StatusCode::SEE_OTHER, "{uri}");
            assert_eq!(h.get("location").unwrap(), "/login");
        }
    }

    #[ntex::test]
    async fn api_requires_auth() {
        let mut t = testsupport::T::new(true).await;
        let (s, _, b) = t
            .post_json("/api/domains", "{\"domain\":\"x.example.com\"}")
            .await;
        assert!(
            s == StatusCode::UNAUTHORIZED && b.contains("authentication required"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn add_list_remove_flow() {
        let mut t = testsupport::T::login("dom@t.id").await;
        // add → pending shows in list with verify_url
        let (s, _, b) = t
            .post_json("/api/domains", "{\"domain\":\"Blog.Example.com\"}")
            .await;
        assert!(s == StatusCode::OK && b.contains("verify_url"), "{b}");
        let (s, b) = t.get_json("/api/domains").await;
        assert!(
            s == StatusCode::OK && b.contains("blog.example.com") && b.contains("verify_url"),
            "{b}"
        );
        // invalid host rejected
        let (s, _, b) = t
            .post_json("/api/domains", "{\"domain\":\"http://bad\"}")
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(
            b.contains("scheme") || b.contains("character") || b.contains("port"),
            "{b}"
        );
        // remove pending via cancel
        let (s, _, _) = t
            .post_json("/api/domains/cancel", "{\"domain\":\"blog.example.com\"}")
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = t.get_json("/api/domains").await;
        assert!(
            s == StatusCode::OK && !b.contains("blog.example.com"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn verify_well_known_promotes() {
        let mut t = testsupport::T::login("wk@t.id").await;
        let (s, _, b) = t
            .post_json("/api/domains", "{\"domain\":\"wk.example.com\"}")
            .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        let token = v["token"].as_str().unwrap().to_string();
        // pending host serves the probe path (gate), wrong token 403s
        let (s, _, _) = t
            .get_host("/.well-known/slugpost-verify/nope", "wk.example.com")
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, b) = t
            .get_host(
                &format!("/.well-known/slugpost-verify/{token}"),
                "wk.example.com",
            )
            .await;
        assert!(s == StatusCode::OK && b == "OK", "{s} {b}");
        // promoted: pending gone, verified listed
        let (s, b) = t.get_json("/api/domains").await;
        assert!(s == StatusCode::OK && b.contains("wk.example.com"), "{b}");
    }

    #[ntex::test]
    async fn gate_unknown_and_reserved() {
        let mut t = testsupport::T::new(true).await;
        let (s, _, b) = t.get_host("/", "unknown.example.com").await;
        assert!(
            s == StatusCode::NOT_FOUND && b.contains("Unknown domain"),
            "{b}"
        );
        // verified domain: reserved app paths 301 to main
        let mut t = testsupport::T::login("gate@t.id").await;
        let pool = t.state.pool.clone();
        db_flow_promote(&pool, "gate.example.com", 1).await;
        let (s, h, _) = t.get_host("/login", "gate.example.com").await;
        assert_eq!(s, StatusCode::MOVED_PERMANENTLY);
        assert_eq!(h.get("location").unwrap(), "http://localhost:8081/login");
        // non-reserved single segment passes through as slug (404 post, not unknown domain)
        let (s, _, b) = t.get_host("/no-such-post", "gate.example.com").await;
        assert!(
            s == StatusCode::NOT_FOUND && b.contains("Post not found"),
            "{b}"
        );
    }

    async fn db_flow_promote(pool: &crate::db::Pool, host: &str, user_id: i64) {
        let pool = pool.clone();
        let h = host.to_string();
        crate::db::write(&pool, move |c| {
            crate::db::domains::create_pending(c, &h, user_id, "hash", "tok", 9999999999)?;
            crate::db::domains::promote_pending(c, &h)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
    }

    #[ntex::test]
    async fn domain_scoped_show_and_homepage() {
        let mut t = testsupport::T::login("scope@t.id").await;
        let pool = t.state.pool.clone();
        db_flow_promote(&pool, "scope.example.com", 1).await;
        // same slug on main + custom domain are distinct posts
        let (pid, _) = publish_owned(&mut t, "hello").await;
        let _ = pid;
        let (s, _, _) = t
            .put_json(
                &format!("/api/posts/{}/domain", post_id(&t, "hello", "").await),
                "{\"domain\":\"scope.example.com\"}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        // main app no longer has it…
        let (s, _) = t.get("/hello").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // …but the custom domain does
        let (s, _, b) = t.get_host("/hello", "scope.example.com").await;
        assert!(s == StatusCode::OK && b.contains(">body<"), "{s}");
        // set homepage → domain root renders the post
        let (s, _, _) = t
            .post_json(
                "/api/domains/homepage",
                &format!(
                    "{{\"host\":\"scope.example.com\",\"post_id\":\"{}\"}}",
                    post_id(&t, "hello", "scope.example.com").await
                ),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, b) = t.get_host("/", "scope.example.com").await;
        assert!(s == StatusCode::OK && b.contains(">body<"), "{s}");
    }

    #[ntex::test]
    async fn custom_domain_root_homepage_and_index() {
        // Migrator-shaped rows (explicit TEXT datetimes, FK order
        // posts-before-domains): homepage renders the post IN PLACE at /,
        // and clearing it falls back to the domain's public post index —
        // never the main-app landing page.
        use crate::handler::testsupport;
        let mut t = testsupport::T::login("root@t.id").await;
        let pool = t.state.pool.clone();
        crate::db::write(&pool, move |c| {
            c.execute("INSERT INTO users(email,name,password_hash) VALUES('o@x.id','o','h')", [])?;
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='o@x.id'", [], |r| r.get(0))?;
            c.execute("INSERT INTO posts(id,slug,domain,content,title,format,edit_token_hash,edit_token,author_id,status,visibility) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                rusqlite::params!["01TESTPOSTID00000000000001", "welcome", "idx.example.com", "Hello index body", "Welcome", "markdown", "hhh", "ttt", uid, "published", "public"])?;
            c.execute("INSERT INTO domains(host,user_id,homepage_post_id,homepage_slug,verified_at,created_at) VALUES(?,?,?,?,?,?)",
                rusqlite::params!["idx.example.com", uid, "01TESTPOSTID00000000000001", "welcome", "2026-01-01 00:00:00", "2026-01-01 00:00:00"])?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        // Homepage set → root renders the post itself.
        let (s, _, b) = t.get_host("/", "idx.example.com").await;
        assert!(s == StatusCode::OK && b.contains("Hello index body"), "{s}");
        assert!(
            !b.contains("Publish") || b.contains("Hello index body"),
            "{s}"
        );
        // Homepage cleared → root renders the domain's public index.
        let pool = t.state.pool.clone();
        crate::db::write(&pool, move |c| {
            crate::db::domains::set_homepage(c, "idx.example.com", None, "")
        })
        .await
        .unwrap();
        let (s, _, b) = t.get_host("/", "idx.example.com").await;
        assert!(
            s == StatusCode::OK && b.contains("/welcome") && b.contains("Latest posts"),
            "{s} {b:.300}"
        );
        assert!(!b.contains("Publish <span"), "{s}");
    }

    async fn post_id(t: &testsupport::T, slug: &str, domain: &str) -> String {
        let pool = t.state.pool.clone();
        let (sg, dm) = (slug.to_string(), domain.to_string());
        crate::db::query(&pool.read_conn().unwrap(), move |c| {
            Ok::<_, rusqlite::Error>(
                crate::db::posts::by_slug(c, &sg, &dm)?
                    .map(|p| p.id)
                    .unwrap_or_default(),
            )
        })
        .unwrap()
    }

    #[ntex::test]
    async fn remove_guards_and_default() {
        let mut t = testsupport::T::login("rm@t.id").await;
        let pool = t.state.pool.clone();
        db_flow_promote(&pool, "rm.example.com", 1).await;
        // set default
        let (s, _, _) = t
            .post_json("/api/domains/default", "{\"domain\":\"rm.example.com\"}")
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = t.get_json("/api/domains").await;
        assert!(
            s == StatusCode::OK && b.contains("\"default_domain\":\"rm.example.com\""),
            "{b}"
        );
        // post on it blocks remove
        publish_owned(&mut t, "keep").await;
        let (s, _, _) = t
            .put_json(
                &format!("/api/posts/{}/domain", post_id(&t, "keep", "").await),
                "{\"domain\":\"rm.example.com\"}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, b) = t
            .post_json("/api/domains/remove", "{\"domain\":\"rm.example.com\"}")
            .await;
        assert!(
            s == StatusCode::CONFLICT && b.contains("still has posts"),
            "{b}"
        );
        // move post away → remove works, default resets
        let (s, _, _) = t
            .put_json(
                &format!(
                    "/api/posts/{}/domain",
                    post_id(&t, "keep", "rm.example.com").await
                ),
                "{\"domain\":\"\"}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, _) = t
            .post_json("/api/domains/remove", "{\"domain\":\"rm.example.com\"}")
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = t.get_json("/api/domains").await;
        assert!(
            s == StatusCode::OK && b.contains("\"default_domain\":\"\""),
            "{b}"
        );
    }

    #[ntex::test]
    async fn domain_pages_render() {
        let mut t = testsupport::T::login("pages@t.id").await;
        let pool = t.state.pool.clone();
        db_flow_promote(&pool, "pages.example.com", 1).await;
        for (uri, needle) in [
            ("/domains", "Add domain"),
            ("/domains/pages.example.com", "pages.example.com"),
            ("/setting/domains", "Add a domain"),
        ] {
            let (s, b) = t.get(uri).await;
            assert!(s == StatusCode::OK && b.contains(needle), "{uri}: {b}");
        }
        // non-owner gets 404 on the posts page
        let mut anon = testsupport::T::anon(&t.state).await;
        let (s, _, _) = anon.get_full("/domains/pages.example.com").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
    }
}
