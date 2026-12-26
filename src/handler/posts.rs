//! Slugpost post flows: publish (form + API), view, password gate, success.
//! Port of v2 PostHandler + postService, rendered through Sailfish so the
//! pages are byte-identical to the Svelte/templ originals.

use std::collections::HashMap;

use ntex::http::{header, header::HeaderValue, HeaderMap, StatusCode};
use ntex::web::{self, HttpRequest, HttpResponse};
use serde::Deserialize;

use super::{html, Ctx, WorkerState};
use crate::{audit, auth, db, markdown, middleware as mw, templates};

#[derive(Deserialize)]
pub(crate) struct SlugToken {
    slug: String,
    token: String,
}

pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(web::resource("/my-posts").route(web::get().to_with_state(my_posts)));
    cfg.service(
        web::resource("/publish")
            .route(web::get().to_with_state(create))
            .route(web::post().to_with_state(store)),
    );
    cfg.service(web::resource("/api/publish").route(web::post().to_with_state(api_publish)));
    cfg.service(
        web::resource("/api/check-slug/{slug}").route(web::get().to_with_state(check_slug)),
    );
    cfg.service(web::resource("/api/preview").route(web::post().to(preview)));
    cfg.service(web::resource("/elementor").route(web::get().to_with_state(elementor)));
    cfg.service(
        web::resource("/api/elementor/publish").route(web::post().to_with_state(elementor_publish)),
    );
    cfg.service(web::resource("/success").route(web::get().to_with_state(success)));
    cfg.service(web::resource("/claim/{slug}").route(web::get().to_with_state(claim)));
    cfg.service(web::resource("/api/posts/{id}/delete").route(web::post().to_with_state(destroy)));
    cfg.service(
        web::resource("/api/posts/{id}/domain").route(web::put().to_with_state(move_domain)),
    );
    cfg.service(
        web::resource("/{slug}/edit/{token}")
            .route(web::get().to_with_state(edit))
            .route(web::post().to_with_state(update)),
    );
    cfg.service(
        web::resource("/{slug}/settings/{token}")
            .route(web::get().to_with_state(settings))
            .route(web::post().to_with_state(update_settings)),
    );
    cfg.service(web::resource("/{slug}/visual/{token}").route(web::get().to_with_state(visual)));
    cfg.service(
        web::resource("/{slug}/builder/{token}").route(web::get().to_with_state(builder_editor)),
    );
    cfg.service(
        web::resource("/{slug}/builder/{token}/save")
            .route(web::post().to_with_state(builder_save)),
    );
    cfg.service(
        web::resource("/{slug}/builder/{token}/publish")
            .route(web::post().to_with_state(builder_publish)),
    );
    cfg.service(web::resource("/{slug}").route(web::get().to_with_state(show)));
    cfg.service(
        web::resource("/{slug}/password").route(web::post().to_with_state(prompt_password)),
    );
}

fn redirect(loc: &str, headers: HeaderMap) -> HttpResponse {
    let mut r = HttpResponse::Ok()
        .status(StatusCode::SEE_OTHER)
        .body(ntex::util::Bytes::new());
    for (k, v) in headers.iter() {
        if *k == header::SET_COOKIE {
            r.headers_mut().append(k.clone(), v.clone());
        } else {
            r.headers_mut().insert(k.clone(), v.clone());
        }
    }
    r.headers_mut()
        .insert(header::LOCATION, loc.parse().unwrap());
    r
}

fn json_ok(v: serde_json::Value) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("application/json")
        .body(v.to_string())
}

fn json_err(status: StatusCode, msg: &str) -> HttpResponse {
    HttpResponse::Ok()
        .status(status)
        .content_type("application/json")
        .body(format!("{{\"error\":{msg:?}}}"))
}

pub(crate) fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Host part of BASE_URL for the slug prefix + success display.
pub fn main_host(base_url: &str) -> String {
    let s = base_url.trim();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    s.split('/').next().unwrap_or(s).to_string()
}

fn slug_uid() -> String {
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

fn edit_token() -> (String, String) {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    let raw: String = b.iter().map(|x| format!("{x:02x}")).collect();
    (raw.clone(), auth::token::hash_token(&raw))
}

pub(crate) fn slug_user(ctx: &Ctx) -> Option<templates::SlugUser> {
    ctx.user.as_ref().map(|u| {
        let avatar = u.avatar.clone();
        templates::SlugUser::new(u.display(), u.email.clone(), avatar)
    })
}

fn client_ip(ctx: &Ctx, s: &WorkerState) -> String {
    mw::ip::real_ip(&ctx.headers, None, s.cfg.trust_proxy).to_string()
}

fn user_agent(ctx: &Ctx) -> String {
    ctx.headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn audit_publish(s: &WorkerState, ctx: &Ctx, event: &str, slug: &str, user_id: &str) {
    audit::log(
        &s.cfg.db_path,
        event,
        slug,
        user_id,
        &client_ip(ctx, s),
        &user_agent(ctx),
    );
}

/// Constant-time compare (password cookie vs stored hash).
fn pw_cookie_ok(post_hash: &str, cookie: &str) -> bool {
    if post_hash.is_empty() || cookie.is_empty() || post_hash.len() != cookie.len() {
        return false;
    }
    post_hash
        .bytes()
        .zip(cookie.bytes())
        .fold(0u8, |a, (x, y)| a | (x ^ y))
        == 0
}

// --- publish form (SSR page) ---

async fn create(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let _pool = s.pool.clone();
    let uid = ctx.user.as_ref().map(|u| u.id);
    let (domains, default_domain) = if let Some(id) = uid {
        s.read(move |c| {
            let hosts = db::domains::list_hosts_by_user(c, id)?;
            let def = db::users::default_domain(c, id).unwrap_or_default();
            Ok::<_, rusqlite::Error>((hosts, def))
        })
        .unwrap_or_default()
    } else {
        (Vec::new(), String::new())
    };
    let show = !domains.is_empty();
    let body = templates::s(templates::PublishT {
        main_domain: main_host(&s.cfg.base_url),
        domains,
        default_domain,
        show_domains: show,
        has_user: ctx.user.is_some(),
    });
    html(templates::slug_page(
        &ctx.csrf,
        slug_user(&ctx),
        "new",
        body,
    ))
}

#[derive(Deserialize, Default)]
pub(crate) struct PublishRequest {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub domain: String,
    /// Editable builder source (DocState JSON). Only stored for format='builder'.
    #[serde(default)]
    pub builder_doc: String,
    /// renderStatic font needs JSON. Only stored for format='builder'.
    #[serde(default)]
    pub builder_fonts: String,
    #[serde(default)]
    pub description: String,
    /// public/unlisted/password/private. Empty = keep default.
    #[serde(default)]
    pub visibility: String,
    #[serde(default)]
    pub scheduled_at: i64,
    #[serde(default)]
    pub expires_at: i64,
}

pub(crate) fn normalize_format(f: &str) -> Result<&str, ()> {
    if f.is_empty() {
        return Ok("markdown");
    }
    if f == "markdown" || f == "html" || f == "builder" {
        Ok(f)
    } else {
        Err(())
    }
}

pub(crate) fn normalize_status(status: &str, scheduled_at: Option<i64>) -> String {
    let mut st = if status.is_empty() {
        "published"
    } else {
        status
    };
    if st == "published" {
        if let Some(t) = scheduled_at {
            if t > now_secs() {
                st = "scheduled";
            }
        }
    }
    st.to_string()
}

pub(crate) fn millis_to_secs(ms: i64) -> Option<i64> {
    if ms > 0 {
        Some(ms / 1000)
    } else {
        None
    }
}

pub(crate) struct Published {
    pub id: String,
    pub slug: String,
    pub domain: String,
    pub edit_token: String,
}

/// Shared create path for form + API publishes. Returns the public post row.
pub(crate) async fn do_publish(
    s: &WorkerState,
    req: PublishRequest,
    user_id: Option<i64>,
    auto_slug: bool,
) -> Result<Published, (StatusCode, String)> {
    let err = |st: StatusCode, m: &str| (st, m.to_string());
    let errs = crate::validate::post_content(&req.content, &req.format);
    if !errs.is_empty() {
        if req.content.trim().is_empty() {
            return Err(err(StatusCode::BAD_REQUEST, "content is required"));
        }
        if let Some(m) = errs.get("content") {
            return Err(err(StatusCode::BAD_REQUEST, m));
        }
        return Err(err(
            StatusCode::BAD_REQUEST,
            "invalid format; must be 'markdown', 'html', or 'builder'",
        ));
    }
    let format = normalize_format(&req.format).map_err(|_| {
        err(
            StatusCode::BAD_REQUEST,
            "invalid format; must be 'markdown', 'html', or 'builder'",
        )
    })?;
    let domain = db::domains::normalize(&req.domain);
    if !domain.is_empty() {
        let uid = user_id.ok_or_else(|| {
            err(
                StatusCode::UNAUTHORIZED,
                "publishing to a custom domain requires authentication",
            )
        })?;
        let _pool = s.pool.clone();
        let dom = domain.clone();
        let owner: Option<i64> = s
            .read(move |c| {
                Ok::<_, rusqlite::Error>(db::domains::by_host(c, &dom)?.map(|d| d.user_id))
            })
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
        match owner {
            None => {
                return Err(err(
                    StatusCode::NOT_FOUND,
                    "custom domain not found or not verified",
                ))
            }
            Some(o) if o != uid => {
                return Err(err(
                    StatusCode::FORBIDDEN,
                    "you do not own this custom domain",
                ))
            }
            _ => {}
        }
    }

    let mut slug = req.slug.trim().to_string();
    if slug.is_empty() {
        if !auto_slug {
            return Err(err(StatusCode::BAD_REQUEST, "slug is required"));
        }
        slug = auto_slug_for(s, &req, &domain).await?;
    }
    if !crate::validate::slug_format(&slug).is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "slug must contain only lowercase letters, numbers, and hyphens",
        ));
    }
    let _pool = s.pool.clone();
    let (sg, dm) = (slug.clone(), domain.clone());
    let taken: bool = s
        .read(move |c| db::posts::is_slug_taken(c, &sg, &dm))
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    if taken {
        return Err(err(
            StatusCode::CONFLICT,
            "This slug is already taken. Please choose another one.",
        ));
    }

    let mut title = req.title.trim().to_string();
    if title.is_empty() {
        title = markdown::extract_title(&req.content, format);
    }
    if title.is_empty() {
        title = slug.clone();
    }
    let scheduled_at = millis_to_secs(req.scheduled_at);
    let expires_at = millis_to_secs(req.expires_at);
    let status = normalize_status(&req.status, scheduled_at);
    if !["published", "scheduled", "draft"].contains(&status.as_str()) {
        return Err(err(StatusCode::BAD_REQUEST, "invalid status"));
    }

    let mut description = req.description.trim().to_string();
    if description.len() > 500 {
        description.truncate(500);
    }
    let visibility = if req.visibility.is_empty() {
        "public".to_string()
    } else {
        if !crate::validate::visibility(&req.visibility).is_empty() {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "invalid visibility; must be public, unlisted, password, or private",
            ));
        }
        req.visibility.clone()
    };
    let id = slug_uid();
    let (raw_token, token_hash) = edit_token();
    let author_id = user_id;
    let pool = s.pool.clone();
    let p = db::posts::NewPost {
        id: id.clone(),
        slug: slug.clone(),
        domain: domain.clone(),
        content: req.content,
        title,
        format: format.to_string(),
        edit_token_hash: token_hash,
        edit_token: raw_token.clone(),
        author_id,
        status,
        scheduled_at,
        expires_at,
        builder_doc: req.builder_doc,
        builder_fonts: req.builder_fonts,
        description,
        visibility,
    };
    db::write(&pool, move |c| db::posts::create(c, &p))
        .await
        .map_err(|_| {
            err(
                StatusCode::CONFLICT,
                "This slug is already taken. Please choose another one.",
            )
        })?;
    Ok(Published {
        id,
        slug,
        domain,
        edit_token: raw_token,
    })
}

pub(crate) fn public_url(domain: &str, slug: &str) -> String {
    if domain.is_empty() {
        format!("/{slug}")
    } else {
        format!("https://{domain}/{slug}")
    }
}

/// Auto-slug: base from title/first-H1, then up to 10 suffixed candidates.
async fn auto_slug_for(
    s: &WorkerState,
    req: &PublishRequest,
    domain: &str,
) -> Result<String, (StatusCode, String)> {
    let err = |st: StatusCode, m: &str| (st, m.to_string());
    let mut base = if !req.title.trim().is_empty() {
        markdown::slugify(&req.title)
    } else {
        String::new()
    };
    if base.is_empty() {
        let fmt = if req.format.is_empty() {
            "markdown"
        } else {
            &req.format
        };
        base = markdown::slugify(&markdown::extract_title(&req.content, fmt));
    }
    if base.is_empty() {
        base = format!("post-{}", now_secs());
    }
    if base.len() > 80 {
        base.truncate(80);
    }
    let mut candidates = vec![base.clone()];
    for _ in 0..10 {
        candidates.push(format!("{}-{}", base, random_suffix()));
    }
    for slug in candidates {
        if !crate::validate::slug_format(&slug).is_empty() {
            continue;
        }
        let _pool = s.pool.clone();
        let (sg, dm) = (slug.clone(), domain.to_string());
        let taken: bool = s
            .read(move |c| db::posts::is_slug_taken(c, &sg, &dm))
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
        if !taken {
            return Ok(slug);
        }
    }
    Err(err(
        StatusCode::CONFLICT,
        "This slug is already taken. Please choose another one.",
    ))
}

fn random_suffix() -> String {
    use rand::Rng;
    const ABC: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    (0..4)
        .map(|_| ABC[rng.gen_range(0..ABC.len())] as char)
        .collect()
}

fn rate_limited(s: &WorkerState, ctx: &Ctx) -> Option<HttpResponse> {
    let authed = ctx.user.is_some();
    let key = match &ctx.user {
        Some(u) => u.id.to_string(),
        None => client_ip(ctx, s),
    };
    if s.publish_limit.allow(authed, &key) {
        return None;
    }
    let msg = if authed {
        mw::publish_limit::AUTH_MSG
    } else {
        mw::publish_limit::ANON_MSG
    };
    Some(json_err(StatusCode::TOO_MANY_REQUESTS, msg))
}

async fn store(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    json_req: web::types::Json<PublishRequest>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let req = json_req.into_inner();
    if let Some(r) = rate_limited(s, &ctx) {
        return r;
    }
    let uid = ctx.user.as_ref().map(|u| u.id);
    match do_publish(s, req, uid, false).await {
        Ok(p) => {
            let uid_s = uid.map(|i| i.to_string()).unwrap_or_default();
            audit_publish(s, &ctx, "publish", &p.slug, &uid_s);
            json_ok(serde_json::json!({
                "success": true,
                "post_id": p.id,
                "slug": p.slug,
                "domain": p.domain,
                "public_url": public_url(&p.domain, &p.slug),
                "edit_url": format!("/{}/edit/{}", p.slug, p.edit_token),
                "edit_token": p.edit_token,
            }))
        }
        Err((st, m)) => json_err(st, &m),
    }
}

async fn api_publish(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    json_req: web::types::Json<PublishRequest>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let req = json_req.into_inner();
    if let Some(r) = rate_limited(s, &ctx) {
        return r;
    }
    let uid = ctx.user.as_ref().map(|u| u.id);
    match do_publish(s, req, uid, true).await {
        Ok(p) => {
            let uid_s = uid.map(|i| i.to_string()).unwrap_or_default();
            audit_publish(s, &ctx, "publish_api", &p.slug, &uid_s);
            let _pool = s.pool.clone();
            let row = s
                .read({
                    let id = p.id.clone();
                    move |c| db::posts::by_id(c, &id)
                })
                .ok()
                .flatten();
            let post = match row {
                Some(r) => api_post_json(&r, &p.edit_token, true),
                None => serde_json::json!({"id": p.id, "slug": p.slug}),
            };
            HttpResponse::Ok()
                .status(StatusCode::CREATED)
                .content_type("application/json")
                .body(serde_json::json!({"success": true, "post": post}).to_string())
        }
        Err((st, m)) => json_err(st, &m),
    }
}

fn api_post_json(
    r: &db::posts::PostRow,
    edit_token: &str,
    with_content: bool,
) -> serde_json::Value {
    let mut v = serde_json::json!({
        "id": r.id,
        "slug": r.slug,
        "title": r.title,
        "format": r.format,
        "status": r.status,
        "visibility": if r.visibility.is_empty() { "public".to_string() } else { r.visibility.clone() },
        "description": r.description,
        "thumbnail": r.thumbnail,
        "view_count": r.view_count,
        "author_id": r.author_id,
        "edit_token": edit_token,
        "domain": r.domain,
        "public_url": public_url(&r.domain, &r.slug),
        "edit_url": format!("/{}/edit/{}", r.slug, edit_token),
        "created_at": r.created_at,
        "updated_at": r.updated_at,
    });
    if with_content {
        v["content"] = serde_json::Value::String(r.content.clone());
    }
    v
}

// --- slug check + preview ---

async fn check_slug(
    s: &WorkerState,
    _: (),
    slug: web::types::Path<String>,
    q: web::types::Query<HashMap<String, String>>,
) -> HttpResponse {
    let slug = slug.into_inner();
    let q = q.into_inner();
    let domain = db::domains::normalize(q.get("domain").map(String::as_str).unwrap_or(""));
    let (available, message) = if !crate::validate::slug_format(&slug).is_empty() {
        (
            false,
            "Slug must contain only lowercase letters, numbers, and hyphens".to_string(),
        )
    } else {
        let _pool = s.pool.clone();
        let (sg, dm) = (slug.clone(), domain.clone());
        match s.read(move |c| db::posts::is_slug_taken(c, &sg, &dm)) {
            Err(_) => {
                return json_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Error checking slug availability",
                );
            }
            Ok(true) => (
                false,
                if domain.is_empty() {
                    "This slug is already taken".to_string()
                } else {
                    "This slug is already taken on this domain".to_string()
                },
            ),
            Ok(false) => (true, "This slug is available".to_string()),
        }
    };
    json_ok(serde_json::json!({"available": available, "message": message}))
}

#[derive(Deserialize)]
struct PreviewRequest {
    #[serde(default)]
    content: String,
    #[serde(default)]
    format: String,
}

async fn preview(req: web::types::Json<PreviewRequest>) -> HttpResponse {
    let req = req.into_inner();
    if req.content.trim().is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "content is required");
    }
    let html = if req.format.eq_ignore_ascii_case("html") {
        req.content
    } else {
        markdown::render(&req.content)
    };
    json_ok(serde_json::json!({
        "success": true,
        "html": html,
        "chroma_css": markdown::code_css_light(),
        "chroma_css_dark": markdown::code_css_dark(),
    }))
}

// --- success page ---

async fn success(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    q: web::types::Query<HashMap<String, String>>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let q = q.into_inner();
    let (slug, token) = match (q.get("slug"), q.get("token")) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => (a.clone(), b.clone()),
        _ => return redirect("/", HeaderMap::new()),
    };
    let _pool = s.pool.clone();
    let hash = auth::token::hash_token(&token);
    let claimed: Option<bool> = s
        .read(move |c| {
            Ok::<_, rusqlite::Error>(
                db::posts::by_token_hash(c, &hash)?
                    .filter(|p| p.slug == slug)
                    .map(|p| p.author_id.is_some()),
            )
        })
        .unwrap_or(None);
    let is_claimed = claimed.unwrap_or(false);
    // Domain for the public URL: look the post up again (cheap, cached page).
    let _pool = s.pool.clone();
    let hash2 = auth::token::hash_token(&token);
    let domain: String = s
        .read(move |c| {
            Ok::<_, rusqlite::Error>(
                db::posts::by_token_hash(c, &hash2)?
                    .map(|p| p.domain)
                    .unwrap_or_default(),
            )
        })
        .unwrap_or_default();
    let pub_url = public_url(&domain, &q["slug"]);
    let edit_url = format!("/{}/edit/{}", q["slug"], token);
    let body = templates::s(templates::SuccessT {
        slug: q["slug"].clone(),
        edit_token: token,
        public_url: pub_url,
        edit_url,
        show_claim: ctx.user.is_some() && !is_claimed,
    });
    html(templates::slug_page(&ctx.csrf, slug_user(&ctx), "", body))
}

// --- public post view ---

/// Styled error page in the SlugPost shell (replaces bare `<h1>` fallbacks
/// so mistyped slugs or bad links look like the 404 page, not a broken render).
fn not_found_page(ctx: &Ctx, status: StatusCode, title: &str) -> HttpResponse {
    let body = templates::s(templates::ErrorT {
        code: status.as_u16(),
        title: title.into(),
    });
    let html = templates::slug_page_with_title(&ctx.csrf, title, slug_user(ctx), "", body);
    HttpResponse::Ok()
        .status(status)
        .content_type("text/html; charset=utf-8")
        .body(html)
}

async fn show(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    slug: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let slug = slug.into_inner();
    render_post(s, &ctx, slug).await
}

/// Anonymous cache: public post pages viewed without a session may be
/// shared-cached (browser + Cloudflare edge via the site's cache rule,
/// which bypasses whenever the `slugpost_session` cookie is present).
/// Logged-in views stay private (personalized nav/edit UI). Password-gated
/// posts never cache — an unlocked anonymous view carries the full content
/// and must not leak to the edge. `security::security` only fills
/// Cache-Control when the handler left it unset, so this wins.
fn anon_cache(ctx: &Ctx, p: &db::posts::PostRow, resp: &mut HttpResponse) {
    if ctx.user.is_none() && p.visibility != "password" && p.password_hash.is_empty() {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=60, s-maxage=300"),
        );
    }
}

/// Tracker injection (Cloudflare-beacon pattern): every rendered post gets
/// one synchronous `<script src="views.js" data-slug="...">` right before
/// `</body>`. The tag is identical for all viewers (the slug is page
/// identity, not client state), so edge-cached pages stay cacheable, and
/// `document.currentScript` reads the slug — no pathname parsing, so
/// custom-domain homepage roots (path `/`) track correctly too. Raw-HTML
/// posts are author bytes, but this single additive tag keeps v2's
/// all-format counting parity; pages without a `</body>` (fragments) are
/// left untouched.
fn inject_views(mut html: String, slug: &str) -> String {
    // ASCII-only folding: byte length and char boundaries are preserved,
    // unlike to_lowercase() where e.g. 'İ' expands and the rfind index
    // lands mid-character in the original (panic in prod on Turkish
    // spam content).
    let Some(i) = html.to_ascii_lowercase().rfind("</body") else {
        return html;
    };
    html.insert_str(
        i,
        &format!(
            "<script src=\"{}\" data-slug=\"{}\"></script>",
            crate::assets::path("views.js"),
            slug
        ),
    );
    html
}

/// Shared post renderer: `show()` (/:slug) and the custom-domain root
/// (homepage post) both land here — same visibility, password, view-count
/// and format handling, no code fork.
pub(crate) async fn render_post(s: &WorkerState, ctx: &Ctx, slug: String) -> HttpResponse {
    let _pool = s.pool.clone();
    let sg = slug.clone();
    let ns = ctx.namespace();
    let row = s
        .read(move |c| db::posts::by_slug(c, &sg, &ns))
        .unwrap_or(None);
    let Some(p) = row else {
        return not_found_page(ctx, StatusCode::NOT_FOUND, "Post not found.");
    };
    if !p.is_visible(now_secs()) {
        return not_found_page(ctx, StatusCode::NOT_FOUND, "Post not found.");
    }
    let viewer = ctx.user.as_ref().map(|u| u.id);
    match p.visibility.as_str() {
        "private" => {
            if viewer.is_none_or(|id| Some(id) != p.author_id) {
                return not_found_page(ctx, StatusCode::NOT_FOUND, "Post not found.");
            }
        }
        "password" => {
            let cookie =
                crate::cookies::get(&ctx.headers, &format!("post_pw_{slug}")).unwrap_or_default();
            if !pw_cookie_ok(&p.password_hash, &cookie) {
                let body = templates::s(templates::PasswordT {
                    slug: slug.clone(),
                    csrf: ctx.csrf.clone(),
                });
                return html(templates::slug_page(&ctx.csrf, slug_user(ctx), "", body));
            }
        }
        _ => {}
    }

    // View counting moved to the client beacon (record_view): edge-cached
    // pages never reach origin, so render-time increments undercount.
    // Fire-and-forget render increments removed — see /api/views/{slug}.

    if p.format == "html" {
        let mut resp = html(inject_views(p.content.clone(), &p.slug));
        resp.headers_mut().insert(
            ntex::http::header::HeaderName::from_static("x-skip-csp"),
            HeaderValue::from_static("1"),
        );
        anon_cache(ctx, &p, &mut resp);
        return resp;
    }

    // Builder snapshots are served full-bleed (no slug shell), like raw HTML
    // but inside a minimal document (fonts + per-release stylesheet).
    if p.format == "builder" {
        let mut description = p.description.clone();
        if description.trim().is_empty() {
            description = p.title.clone();
        }
        let fonts_link = builder_fonts_link(&p.builder_fonts);
        let body = inject_views(
            templates::s(templates::BuilderViewT {
                title: p.title.clone(),
                description,
                has_fonts: !fonts_link.is_empty(),
                fonts_link,
                wb_css: crate::assets::path("wb.css"),
                snapshot: p.content.clone(),
                noindex: !p.is_indexed(),
                canonical_url: if ctx.domain.is_some() {
                    public_url(&ctx.namespace(), &slug)
                } else {
                    format!("/{slug}")
                },
                created_rfc: templates::fmt_rfc3339(&p.created_at),
            }),
            &p.slug,
        );
        let mut resp = html(body);
        resp.headers_mut().insert(
            ntex::http::header::HeaderName::from_static("x-skip-csp"),
            HeaderValue::from_static("1"),
        );
        anon_cache(ctx, &p, &mut resp);
        return resp;
    }

    let rendered_html = markdown::render(&p.content);
    let mut description = p.description.clone();
    if description.trim().is_empty() {
        description = markdown::preview(&p.content, 160);
    }
    let (author_name, author_website) = match p.author_id {
        Some(id) => {
            let _pool = s.pool.clone();
            s.read(move |c| db::users::author_display(c, id))
                .unwrap_or(None)
                .unwrap_or_default()
        }
        None => (String::new(), String::new()),
    };
    // Site theme follows the author (paper default); anonymous posts render paper.
    let site_theme = match p.author_id {
        Some(id) => {
            let _pool = s.pool.clone();
            s.read(move |c| db::users::theme(c, id))
                .unwrap_or_else(|_| "paper".to_string())
        }
        None => "paper".to_string(),
    };
    let has_author = !author_name.trim().is_empty();
    let initial = author_name
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let is_default_og = p.thumbnail.is_empty();
    let og_image = if is_default_og {
        "/public/og-image.webp".to_string()
    } else {
        p.thumbnail.clone()
    };
    let body = templates::s(templates::PostViewT {
        title: p.title.clone(),
        description: description.clone(),
        has_description: !p.description.trim().is_empty(),
        thumbnail: p.thumbnail.clone(),
        has_thumbnail: !p.thumbnail.is_empty(),
        html_content: rendered_html,
        site_theme,
        body_font: p.body_font.clone(),
        code_css: markdown::code_css_light().to_string(),
        code_css_dark: markdown::code_css_dark().to_string(),
        noindex: !p.is_indexed(),
        view_count: p.view_count,
        created_fmt: templates::fmt_date(&p.created_at),
        created_rfc: templates::fmt_rfc3339(&p.created_at),
        updated_fmt: templates::fmt_date(&p.updated_at),
        show_updated: p.updated_at != p.created_at,
        author_name,
        has_author,
        has_website: !author_website.trim().is_empty(),
        author_website,
        author_initial: initial,
        og_image,
        is_default_og,
        canonical_url: if ctx.domain.is_some() {
            public_url(&ctx.namespace(), &slug)
        } else {
            format!("/{slug}")
        },
    });
    let body = inject_views(body, &p.slug);
    let mut resp = html(body);
    anon_cache(ctx, &p, &mut resp);
    resp
}

// --- JS view beacon ---

/// Client-reported view count: edge-cached pages never reach origin, so
/// the page fires one `POST /api/views/{slug}` per tab (guarded by
/// sessionStorage in post.js) and patches the displayed count.
/// Machine group: no session, no CSRF token (cached pages embed a stale
/// one). Per-IP rate limited at the route. Only visible, non-private
/// posts count; password posts require the unlock cookie (else a locked
/// post's counter could be inflated blind, and 404 hides existence).
pub(crate) async fn record_view(
    s: &WorkerState,
    _: (),
    slug: web::types::Path<String>,
    req: HttpRequest,
) -> HttpResponse {
    let slug = slug.into_inner();
    let ns = req
        .extensions()
        .get::<mw::domain::CustomDomain>()
        .map(|d| d.host.clone())
        .unwrap_or_default();
    let cookie = crate::cookies::get(req.headers(), &format!("post_pw_{slug}")).unwrap_or_default();
    let pool = s.pool.clone();
    let n = db::write(&pool, move |c| -> rusqlite::Result<Option<i64>> {
        let p = db::posts::by_slug(c, &slug, &ns)?;
        let Some(p) = p else { return Ok(None) };
        if !p.is_visible(now_secs()) || p.visibility == "private" {
            return Ok(None);
        }
        if p.visibility == "password" && !pw_cookie_ok(&p.password_hash, &cookie) {
            return Ok(None);
        }
        db::posts::increment_view(c, &p.id)?;
        let n: i64 = c.query_row("SELECT view_count FROM posts WHERE id=?", [&p.id], |r| {
            r.get(0)
        })?;
        Ok(Some(n))
    })
    .await
    .unwrap_or(None);
    match n {
        Some(n) => json_ok(serde_json::json!({"success": true, "view_count": n})),
        None => super::text_status(StatusCode::NOT_FOUND, "not found"),
    }
}

// --- password gate ---

#[derive(Deserialize)]
struct PasswordRequest {
    #[serde(default)]
    password: String,
}

async fn prompt_password(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    slug: web::types::Path<String>,
    json_req: web::types::Json<PasswordRequest>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let slug = slug.into_inner();
    let req = json_req.into_inner();
    if req.password.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "Password is required");
    }
    let _pool = s.pool.clone();
    let sg = slug.clone();
    let ns = ctx.namespace();
    let row = s
        .read(move |c| db::posts::by_slug(c, &sg, &ns))
        .unwrap_or(None);
    let Some(p) = row else {
        return json_err(StatusCode::NOT_FOUND, "Post not found");
    };
    if p.visibility != "password" || p.password_hash.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "Post is not password protected");
    }
    if !auth::password::verify(&p.password_hash, &req.password) {
        return json_err(StatusCode::UNAUTHORIZED, "Incorrect password");
    }
    let secure = s.cfg.env == "prod"
        && ctx
            .headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            == Some("https");
    let mut attrs = format!(
        "Path=/{slug}; Max-Age={}; HttpOnly; SameSite=Lax",
        365 * 24 * 3600
    );
    if secure {
        attrs.push_str("; Secure");
    }
    let mut h = HeaderMap::new();
    h.append(
        header::SET_COOKIE,
        crate::cookies::set_cookie(&format!("post_pw_{slug}"), &p.password_hash, &attrs)
            .parse()
            .unwrap(),
    );
    let mut r = HttpResponse::Ok()
        .header(header::CONTENT_TYPE, "application/json")
        .body("{\"success\":true}");
    for (k, v) in h.iter() {
        r.headers_mut().append(k.clone(), v.clone());
    }
    r
}

// --- edit / settings (token-gated) ---

/// Token-gated post lookup shared by edit + settings flows.
/// Quarantined posts are invisible here too: the token owner cannot
/// edit/resurrect them — only an admin restore re-opens the link.
fn post_by_slug_token(
    s: &WorkerState,
    slug: &str,
    token: &str,
) -> Result<db::posts::PostRow, StatusCode> {
    let hash = auth::token::hash_token(token);
    let row = s
        .read(|c| db::posts::by_token_hash(c, &hash))
        .unwrap_or(None);
    match row {
        Some(p) if p.slug == slug && p.moderation_status != "quarantined" => Ok(p),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

fn edit_payload(p: &db::posts::PostRow) -> templates::EditPostPayload {
    let title_or_untitled = if p.title.trim().is_empty() {
        "Untitled".to_string()
    } else {
        p.title.clone()
    };
    templates::EditPostPayload {
        id: p.id.clone(),
        slug: p.slug.clone(),
        title: p.title.clone(),
        title_or_untitled,
        content: p.content.clone(),
        format: p.format.clone(),
        domain: p.domain.clone(),
        public_url: public_url(&p.domain, &p.slug),
        view_count: p.view_count,
        created_at: p.created_at.clone(),
        updated_at: p.updated_at.clone(),
    }
}

async fn edit(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    p: web::types::Path<SlugToken>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let p = p.into_inner();
    let slug = p.slug;
    let token = p.token;
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return not_found_page(&ctx, StatusCode::NOT_FOUND, "Invalid edit link."),
    };
    let payload = edit_payload(&p);
    let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    let back_href = if ctx.user.is_some() {
        "/my-posts".to_string()
    } else {
        "/".to_string()
    };
    // Builder posts live in the React studio, not the code editors.
    if p.format == "builder" {
        let dest = format!("/{slug}/builder/{token}");
        return redirect(&dest, HeaderMap::new());
    }
    if p.format == "html" {
        let body = templates::s(templates::HtmlEditorT {
            post: payload,
            post_json: payload_json,
            slug: p.slug.clone(),
            edit_token: token,
            main_domain: main_host(&s.cfg.base_url),
            back_href,
            has_user: ctx.user.is_some(),
            show_claim: ctx.user.is_some() && p.author_id.is_none(),
            user_initial: slug_user(&ctx).map(|u| u.initial).unwrap_or_default(),
            csrf: ctx.csrf.clone(),
        });
        return html(body);
    }
    let body = templates::s(templates::EditT {
        post: payload,
        post_json: payload_json,
        edit_token: token,
        main_domain: main_host(&s.cfg.base_url),
        back_href,
        has_user: ctx.user.is_some(),
        csrf: ctx.csrf.clone(),
    });
    html(body)
}

/// Visual builder (token-gated, HTML posts only). Markdown posts redirect
/// to the code editor — mirrors v2's VisualBuilder route guard.
async fn visual(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    p: web::types::Path<SlugToken>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let p = p.into_inner();
    let slug = p.slug;
    let token = p.token;
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return not_found_page(&ctx, StatusCode::NOT_FOUND, "Invalid edit link."),
    };
    if p.format != "html" {
        let dest = format!("/{slug}/edit/{token}");
        return redirect(&dest, HeaderMap::new());
    }
    let payload = edit_payload(&p);
    let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    let assets_json = match ctx.user.as_ref().map(|u| u.id) {
        Some(uid) => {
            let _pool = s.pool.clone();
            let rows = s
                .read(move |c| db::assets::list_by_user(c, uid))
                .unwrap_or_default();
            let base = s.cfg.base_url.trim_end_matches('/');
            let items: Vec<serde_json::Value> = rows
                .iter()
                .map(|a| serde_json::json!({"id": a.id, "url": format!("{base}/media/{}", a.s3_key.trim_start_matches('/')), "name": a.name}))
                .collect();
            serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())
        }
        None => "[]".to_string(),
    };
    let body = templates::s(templates::VisualBuilderT {
        post: payload,
        post_json: payload_json,
        edit_token: token.clone(),
        edit_url: format!("/{slug}/edit/{token}"),
        settings_url: format!("/{slug}/settings/{token}"),
        has_user: ctx.user.is_some(),
        assets_json,
        csrf: ctx.csrf.clone(),
    });
    html(body)
}

/// Google Fonts css2 link for stored renderStatic font needs
/// (`builder_fonts` JSON: [{family, weights[], italic}]). Mirrors the
/// exportStandaloneHtml URL scheme in pursae-builder file-save.
pub(crate) fn builder_fonts_link(fonts_json: &str) -> String {
    #[derive(serde::Deserialize)]
    struct Need {
        #[serde(default)]
        family: String,
        #[serde(default)]
        weights: Vec<i64>,
        #[serde(default)]
        italic: bool,
    }
    let needs: Vec<Need> = serde_json::from_str(fonts_json).unwrap_or_default();
    let mut qs: Vec<String> = Vec::new();
    for n in &needs {
        if n.family.trim().is_empty() {
            continue;
        }
        let mut w: Vec<i64> = n
            .weights
            .iter()
            .copied()
            .filter(|w| (100..=900).contains(w))
            .collect();
        w.sort_unstable();
        w.dedup();
        if w.is_empty() {
            w.push(400);
        }
        let fam = n.family.trim().replace(' ', "+");
        let wq: Vec<String> = w.iter().map(|x| x.to_string()).collect();
        if n.italic {
            let r: Vec<String> = wq.iter().map(|x| format!("0,{x}")).collect();
            let i: Vec<String> = wq.iter().map(|x| format!("1,{x}")).collect();
            qs.push(format!(
                "family={fam}:ital,wght@{};{}",
                r.join(";"),
                i.join(";")
            ));
        } else {
            qs.push(format!("family={fam}:wght@{}", wq.join(";")));
        }
    }
    if qs.is_empty() {
        return String::new();
    }
    format!(
        "https://fonts.googleapis.com/css2?{}&display=swap",
        qs.join("&")
    )
}

/// DocState shape check (mirrors pursae-builder server.mjs: sections array).
fn valid_builder_doc(doc: &serde_json::Value) -> bool {
    doc.get("sections").is_some_and(|s| s.is_array())
}

/// Snapshot envelope stored in `content`: per-post CSS + static HTML.
fn builder_snapshot(css: &str, html: &str) -> String {
    format!("<style data-wb-page>\n{css}\n</style>\n{html}")
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Extract absolute http(s) URLs from snapshot markup, in order of
/// first appearance, deduped. Byte-scan bounded by ASCII delimiters.
fn extract_urls(s: &str) -> Vec<String> {
    let bytes = s.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i + 4 <= s.len() {
        if s.get(i..)
            .is_some_and(|rest| rest.starts_with("http://") || rest.starts_with("https://"))
        {
            let mut j = i;
            while j < bytes.len()
                && !matches!(
                    bytes[j],
                    b'"' | b'\'' | b' ' | b'\n' | b'\t' | b'\r' | b')' | b'>' | b'<'
                )
            {
                j += 1;
            }
            // Snapshot markup HTML-escapes attribute ampersands
            // (&amp;); provenance URLs are stored raw. Unescape so
            // lookup (and the blocked check) actually matches.
            let u = s[i..j].replace("&amp;", "&");
            if !out.iter().any(|x| x == &u) {
                out.push(u);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// AI-fetched images (see /api/ai-images) embed license attribution at
/// publish time; a blocked (taken-down) image URL rejects the publish.
/// Returns Err(blocked_urls) when any embedded image is blocked.
async fn apply_ai_image_credits(s: &WorkerState, snapshot: String) -> Result<String, Vec<String>> {
    let urls = extract_urls(&snapshot);
    if urls.is_empty() {
        return Ok(snapshot);
    }
    let urls_q = urls.clone();
    let rows = s
        .read(|c| db::ai::image_sources_by_urls(c, &urls_q))
        .unwrap_or_default();
    if rows.is_empty() {
        return Ok(snapshot);
    }
    let blocked: Vec<String> = rows
        .iter()
        .filter(|r| r.blocked)
        .map(|r| r.url.clone())
        .collect();
    if !blocked.is_empty() {
        return Err(blocked);
    }
    let mut parts: Vec<String> = Vec::new();
    for u in &urls {
        if let Some(r) = rows.iter().find(|r| &r.url == u) {
            let creator = if r.creator.is_empty() {
                "Unknown".to_string()
            } else {
                r.creator.clone()
            };
            let who = if r.source_url.starts_with("http") {
                format!(
                    "<a href=\"{}\">{}</a>",
                    html_escape(&r.source_url),
                    html_escape(&creator)
                )
            } else {
                html_escape(&creator)
            };
            let lic = if r.license_url.starts_with("http") {
                format!(
                    "<a href=\"{}\">{}</a>",
                    html_escape(&r.license_url),
                    html_escape(&r.license_name)
                )
            } else {
                html_escape(&r.license_name)
            };
            parts.push(format!("{who} · {lic} · via {}", html_escape(&r.source)));
        }
    }
    if parts.is_empty() {
        return Ok(snapshot);
    }
    let footer = format!(
        "\n<footer data-slugpost-ai-credits style=\"padding:1rem;font-size:.75rem;opacity:.7\">Photos: {}</footer>",
        parts.join(" · ")
    );
    Ok(format!("{snapshot}{footer}"))
}

struct BuilderShell<'a> {
    ctx: &'a Ctx,
    s: &'a WorkerState,
    mode: &'a str,
    doc_json: &'a str,
    page_json: &'a str,
    title: &'a str,
    save_url: &'a str,
    publish_url: &'a str,
    exit_url: &'a str,
    status: &'a str,
    has_provider: bool,
}

/// Whether the signed-in user already has an AI provider the builder can
/// actually call (OpenAI-driver with models; an OpenRouter row qualifies
/// even with an empty stored list because the server splices in the live
/// free catalog). Drives the builder's locked-AI guide: being logged in
/// alone must not masquerade as "Connected" with no model behind it.
async fn user_has_usable_ai_provider(s: &WorkerState, user_id: i64) -> bool {
    let rows = s
        .read(move |c| db::ai::list_by_user(c, user_id))
        .unwrap_or_default();
    rows.iter().any(|r| {
        r.driver == "openai"
            && (serde_json::from_str::<Vec<String>>(&r.models_json)
                .map(|v| !v.is_empty())
                .unwrap_or(false)
                || r.base_url.contains("openrouter.ai"))
    })
}

fn builder_shell(b: BuilderShell) -> HttpResponse {
    let body = templates::s(templates::BuilderT {
        mode: b.mode.to_string(),
        doc_json: b.doc_json.to_string(),
        page_json: b.page_json.to_string(),
        title: b.title.to_string(),
        site_url: b.s.cfg.base_url.trim_end_matches('/').to_string(),
        save_url: b.save_url.to_string(),
        publish_url: b.publish_url.to_string(),
        exit_url: b.exit_url.to_string(),
        status: b.status.to_string(),
        has_user: if b.ctx.user.is_some() {
            "1".to_string()
        } else {
            String::new()
        },
        has_provider: if b.has_provider {
            "1".to_string()
        } else {
            String::new()
        },
        csrf: b.ctx.csrf.clone(),
        builder_js: crate::assets::path("builder.js"),
        builder_css: crate::assets::path("builder.css"),
        wb_css: crate::assets::path("wb.css"),
    });
    html(body)
}

/// Token-gated React studio for a builder post. Other formats redirect to
/// the code editor (mirrors the visual-builder guard).
async fn builder_editor(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    p: web::types::Path<SlugToken>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let p = p.into_inner();
    let slug = p.slug;
    let token = p.token;
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return not_found_page(&ctx, StatusCode::NOT_FOUND, "Invalid edit link."),
    };
    if p.format != "builder" {
        let dest = format!("/{slug}/edit/{token}");
        return redirect(&dest, HeaderMap::new());
    }
    let page = serde_json::json!({"title": p.title, "slug": p.slug, "description": p.description, "indexable": p.visibility == "public"});
    let exit = if ctx.user.is_some() {
        "/my-posts".to_string()
    } else {
        "/".to_string()
    };
    let has_provider = match ctx.user.as_ref() {
        Some(u) => user_has_usable_ai_provider(s, u.id).await,
        None => false,
    };
    builder_shell(BuilderShell {
        ctx: &ctx,
        s,
        mode: "edit",
        doc_json: &p.builder_doc,
        page_json: &page.to_string(),
        title: &p.title,
        save_url: &format!("/{slug}/builder/{token}/save"),
        publish_url: &format!("/{slug}/builder/{token}/publish"),
        exit_url: &exit,
        status: &p.status,
        has_provider,
    })
}

/// Page title/description cleanup shared by builder save + publish.
/// Empty title falls back; overlong values truncate (same caps as Settings).
fn builder_meta(page: &serde_json::Value, fallback_title: &str) -> (String, String) {
    let mut title = page
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if title.is_empty() {
        title = fallback_title.to_string();
    }
    if title.len() > 200 {
        title.truncate(200);
    }
    let mut desc = page
        .get("description")
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if desc.len() > 500 {
        desc.truncate(500);
    }
    (title, desc)
}

/// indexable toggle → visibility, but never clobbers password/private
/// (those are managed on the Settings page, not in Page settings).
/// Missing toggle (older snapshots) leaves the stored value alone.
fn apply_indexable(current: &str, page: &serde_json::Value) -> String {
    match (current, page.get("indexable").and_then(|v| v.as_bool())) {
        ("password", _) | ("private", _) => current.to_string(),
        (_, Some(false)) => "unlisted".to_string(),
        (_, Some(true)) => "public".to_string(),
        (c, None) => {
            if c.is_empty() {
                "public".to_string()
            } else {
                c.to_string()
            }
        }
    }
}

#[derive(Deserialize, Default)]
struct BuilderSaveRequest {
    #[serde(default)]
    doc: serde_json::Value,
    #[serde(default)]
    page: serde_json::Value,
}

/// Autosave: refresh the editable source only (snapshot on publish).
async fn builder_save(
    s: &WorkerState,
    _: (),
    p: web::types::Path<SlugToken>,
    json_req: web::types::Json<BuilderSaveRequest>,
) -> HttpResponse {
    let p = p.into_inner();
    let slug = p.slug;
    let token = p.token;
    let req = json_req.into_inner();
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return json_err(StatusCode::NOT_FOUND, "Invalid edit link"),
    };
    if p.format != "builder" {
        return json_err(StatusCode::BAD_REQUEST, "post is not a builder post");
    }
    if !valid_builder_doc(&req.doc) {
        return json_err(StatusCode::BAD_REQUEST, "invalid builder document");
    }
    let (title, desc) = builder_meta(&req.page, &p.title);
    let vis = apply_indexable(&p.visibility, &req.page);
    // Immediate rename (Page settings Address): validated + collision
    // checked like the Settings page and the publish path. The editor
    // repoints its save/publish URLs to the returned slug
    // (history.replaceState), so drafting continues on the new address.
    // Empty input keeps the current slug.
    let mut new_slug = p.slug.clone();
    if let Some(want) = req.page.get("slug").and_then(|v| v.as_str()).map(str::trim) {
        if !want.is_empty() && want != p.slug {
            if !crate::validate::slug_format(want).is_empty() {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    "slug must contain only lowercase letters, numbers, and hyphens",
                );
            }
            let _pool = s.pool.clone();
            let (sg, dm) = (want.to_string(), p.domain.clone());
            let taken: bool = s
                .read(move |c| db::posts::is_slug_taken(c, &sg, &dm))
                .unwrap_or(true);
            if taken {
                return json_err(
                    StatusCode::CONFLICT,
                    "This slug is already taken. Please choose another one.",
                );
            }
            new_slug = want.to_string();
        }
    }
    let pool = s.pool.clone();
    let (id, doc) = (p.id.clone(), req.doc.to_string());
    let slug_in_tx = new_slug.clone();
    match db::write(&pool, move |c| {
        db::posts::update_builder_doc(c, &id, &doc, &title, &desc)?;
        if vis != p.visibility {
            db::posts::update_visibility(c, &id, &vis)?;
        }
        if slug_in_tx != p.slug {
            db::posts::update_slug(c, &id, &slug_in_tx)?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .await
    {
        Ok(()) => json_ok(serde_json::json!({"success": true, "slug": new_slug})),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize, Default)]
struct BuilderPublishRequest {
    #[serde(default)]
    doc: serde_json::Value,
    #[serde(default)]
    page: serde_json::Value,
    #[serde(default)]
    html: String,
    #[serde(default)]
    css: String,
    #[serde(default)]
    fonts: serde_json::Value,
}

/// Publish from the studio: render snapshot + doc + title in one write.
async fn builder_publish(
    s: &WorkerState,
    _: (),
    p: web::types::Path<SlugToken>,
    json_req: web::types::Json<BuilderPublishRequest>,
) -> HttpResponse {
    let p = p.into_inner();
    let slug = p.slug;
    let token = p.token;
    let req = json_req.into_inner();
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return json_err(StatusCode::NOT_FOUND, "Invalid edit link"),
    };
    if p.format != "builder" {
        return json_err(StatusCode::BAD_REQUEST, "post is not a builder post");
    }
    if !valid_builder_doc(&req.doc) {
        return json_err(StatusCode::BAD_REQUEST, "invalid builder document");
    }
    if req.html.trim().is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "snapshot html is required");
    }
    if crate::validate::looks_like_binary(&req.html) || crate::validate::looks_like_binary(&req.css)
    {
        return json_err(
            StatusCode::BAD_REQUEST,
            "content appears to be binary data, not text",
        );
    }
    let (title, desc) = builder_meta(&req.page, &p.title);
    // Explicit slug rename (Page settings Address). Validated + collision
    // checked like the Settings page; the editor session ends at publish
    // (redirect), so no stale-URL problem.
    let mut new_slug = p.slug.clone();
    if let Some(want) = req.page.get("slug").and_then(|v| v.as_str()).map(str::trim) {
        if !want.is_empty() && want != p.slug {
            if !crate::validate::slug_format(want).is_empty() {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    "slug must contain only lowercase letters, numbers, and hyphens",
                );
            }
            let _pool = s.pool.clone();
            let (sg, dm) = (want.to_string(), p.domain.clone());
            let taken: bool = s
                .read(move |c| db::posts::is_slug_taken(c, &sg, &dm))
                .unwrap_or(true);
            if taken {
                return json_err(
                    StatusCode::CONFLICT,
                    "This slug is already taken. Please choose another one.",
                );
            }
            new_slug = want.to_string();
        }
    }
    let vis = apply_indexable(&p.visibility, &req.page);
    let fonts = if req.fonts.is_array() {
        req.fonts.to_string()
    } else {
        String::new()
    };
    let snapshot = match apply_ai_image_credits(s, builder_snapshot(&req.css, &req.html)).await {
        Ok(s) => s,
        Err(blocked) => {
            return json_err(
                StatusCode::BAD_REQUEST,
                &format!("{} image(s) were taken down and cannot be published. Remove them and try again.", blocked.len()),
            )
            ;
        }
    };
    let pool = s.pool.clone();
    let id = p.id.clone();
    let slug_in_tx = new_slug.clone();
    let res = db::write(&pool, move |c| {
        db::posts::update_content(
            c,
            &id,
            &db::posts::ContentUpdate {
                content: &snapshot,
                title: &title,
                format: "builder",
                slug: &slug_in_tx,
                status: &p.status,
                scheduled_at: p.scheduled_at,
                expires_at: p.expires_at,
                builder_doc: &req.doc.to_string(),
                builder_fonts: &fonts,
            },
        )?;
        db::posts::update_settings_visibility_desc(c, &id, &vis, &desc)?;
        Ok::<_, rusqlite::Error>(())
    })
    .await;
    match res {
        Ok(()) => json_ok(
            serde_json::json!({"success": true, "redirect": public_url(&p.domain, &new_slug), "slug": new_slug}),
        ),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// Anonymous creation studio (like /publish, but the builder is the form).
/// No post exists yet: drafts live in the browser, publish creates the row.
/// The starter page mirrors web/assets/builder-seed.ts (the TS seed is the
/// single source of copy; this only bootstraps page_json + <title>).
async fn elementor(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let page = serde_json::json!({
        "title": "Welcome to Slugpost",
        "slug": "",
        "description": "Instant publishing: Markdown, HTML, and a visual builder. No account needed.",
    });
    let has_provider = match ctx.user.as_ref() {
        Some(u) => user_has_usable_ai_provider(s, u.id).await,
        None => false,
    };
    builder_shell(BuilderShell {
        ctx: &ctx,
        s,
        mode: "studio",
        doc_json: "",
        page_json: &page.to_string(),
        title: "Welcome to Slugpost",
        save_url: "",
        publish_url: "/api/elementor/publish",
        exit_url: "/my-posts",
        status: "draft",
        has_provider,
    })
}

/// Anonymous builder publish: snapshot + doc in, post row out (auto-slug
/// from the page title, same path as the API publish flow).
async fn elementor_publish(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    json_req: web::types::Json<BuilderPublishRequest>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let req = json_req.into_inner();
    if let Some(r) = rate_limited(s, &ctx) {
        return r;
    }
    if !valid_builder_doc(&req.doc) {
        return json_err(StatusCode::BAD_REQUEST, "invalid builder document");
    }
    if req.html.trim().is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "snapshot html is required");
    }
    let mut title = req
        .page
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if title.is_empty() {
        title = markdown::extract_title(&req.html, "html");
    }
    if title.len() > 200 {
        title.truncate(200);
    }
    // Honor a manual slug when given (same convention as /publish vs
    // /api/publish: explicit slug is validated + 409 on collision, empty
    // falls back to title-derived auto-slug with random suffixes).
    let slug = req
        .page
        .get("slug")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !slug.is_empty() && !crate::validate::slug_format(&slug).is_empty() {
        return json_err(
            StatusCode::BAD_REQUEST,
            "slug must contain only lowercase letters, numbers, and hyphens",
        );
    }
    let auto = slug.is_empty();
    let fonts = if req.fonts.is_array() {
        req.fonts.to_string()
    } else {
        String::new()
    };
    // Description + indexable come from Page settings (new posts default to
    // public; the toggle maps to unlisted, mirroring apply_indexable).
    let mut description = req
        .page
        .get("description")
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if description.len() > 500 {
        description.truncate(500);
    }
    let visibility = match req.page.get("indexable").and_then(|v| v.as_bool()) {
        Some(false) => "unlisted".to_string(),
        _ => "public".to_string(),
    };
    let uid = ctx.user.as_ref().map(|u| u.id);
    let snapshot = match apply_ai_image_credits(s, builder_snapshot(&req.css, &req.html)).await {
        Ok(s) => s,
        Err(blocked) => {
            return json_err(
                StatusCode::BAD_REQUEST,
                &format!("{} image(s) were taken down and cannot be published. Remove them and try again.", blocked.len()),
            )
            ;
        }
    };
    match do_publish(
        s,
        PublishRequest {
            content: snapshot,
            slug,
            title,
            format: "builder".to_string(),
            status: "published".to_string(),
            domain: String::new(),
            builder_doc: req.doc.to_string(),
            builder_fonts: fonts,
            description,
            visibility,
            scheduled_at: 0,
            expires_at: 0,
        },
        uid,
        auto,
    )
    .await
    {
        Ok(p) => {
            let uid_s = uid.map(|i| i.to_string()).unwrap_or_default();
            audit_publish(s, &ctx, "publish_builder", &p.slug, &uid_s);
            json_ok(serde_json::json!({
                "success": true,
                "slug": p.slug,
                "edit_url": format!("/{}/builder/{}", p.slug, p.edit_token),
                "public_url": public_url(&p.domain, &p.slug),
                "redirect": format!("/success?slug={}&token={}", p.slug, p.edit_token),
            }))
        }
        Err((st, m)) => json_err(st, &m),
    }
}

#[derive(Deserialize, Default)]
struct UpdatePostRequest {
    #[serde(default)]
    content: String,
    #[serde(default)]
    format: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    scheduled_at: i64,
    #[serde(default)]
    expires_at: i64,
}

async fn update(
    s: &WorkerState,
    _: (),
    p: web::types::Path<SlugToken>,
    json_req: web::types::Json<UpdatePostRequest>,
) -> HttpResponse {
    let p = p.into_inner();
    let slug = p.slug;
    let token = p.token;
    let req = json_req.into_inner();
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return json_err(StatusCode::NOT_FOUND, "Invalid edit link"),
    };
    let errs = crate::validate::post_content(
        &req.content,
        if req.format.is_empty() {
            &p.format
        } else {
            &req.format
        },
    );
    if !errs.is_empty() {
        if req.content.trim().is_empty() {
            return json_err(StatusCode::BAD_REQUEST, "content is required");
        }
        if let Some(m) = errs.get("content") {
            return json_err(StatusCode::BAD_REQUEST, m);
        }
        return json_err(
            StatusCode::BAD_REQUEST,
            "invalid format; must be 'markdown', 'html', or 'builder'",
        );
    }
    let format = if req.format.is_empty() {
        p.format.clone()
    } else {
        req.format.clone()
    };
    let mut title = markdown::extract_title(&req.content, &format);
    if title.is_empty() {
        title = p.title.clone();
    }
    let scheduled_at = millis_to_secs(req.scheduled_at);
    let expires_at = millis_to_secs(req.expires_at);
    let mut status = if req.status.is_empty() {
        p.status.clone()
    } else {
        normalize_status(&req.status, scheduled_at)
    };
    if !["published", "scheduled", "draft"].contains(&status.as_str()) {
        return json_err(StatusCode::BAD_REQUEST, "invalid status");
    }
    if req.status.is_empty() {
        status = p.status.clone();
    }
    let pool = s.pool.clone();
    let id = p.id.clone();
    let res = db::write(&pool, move |c| {
        db::posts::update_content(
            c,
            &id,
            &db::posts::ContentUpdate {
                content: &req.content,
                title: &title,
                format: &format,
                slug: &p.slug,
                status: &status,
                scheduled_at,
                expires_at,
                builder_doc: &p.builder_doc,
                builder_fonts: &p.builder_fonts,
            },
        )
    })
    .await;
    match res {
        Ok(()) => {
            json_ok(serde_json::json!({"success": true, "message": "Post updated successfully"}))
        }
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

async fn settings(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    p: web::types::Path<SlugToken>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let p = p.into_inner();
    let slug = p.slug;
    let token = p.token;
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return not_found_page(&ctx, StatusCode::NOT_FOUND, "Invalid settings link."),
    };
    let uid = ctx.user.as_ref().map(|u| u.id);
    let is_claimed = p.author_id.is_some();
    let can_delete = uid.is_some_and(|id| Some(id) == p.author_id);
    let mut visibility = p.visibility.clone();
    if visibility.is_empty() {
        visibility = "public".to_string();
    }
    let has_password = !p.password_hash.is_empty();
    let mut verified_domains: Vec<String> = Vec::new();
    if can_delete {
        if let Some(id) = uid {
            let _pool = s.pool.clone();
            verified_domains = s
                .read(move |c| db::domains::list_hosts_by_user(c, id))
                .unwrap_or_default()
                .into_iter()
                .filter(|d| !d.is_empty())
                .collect();
        }
    }
    let title = format!("Settings: {} - SlugPost", p.slug);
    let main_domain = main_host(&s.cfg.base_url);
    let mut domain_options = vec![templates::DomainOpt {
        value: String::new(),
        label: main_domain.clone(),
        is_main: true,
        is_active: p.domain.is_empty(),
    }];
    for d in &verified_domains {
        domain_options.push(templates::DomainOpt {
            value: d.clone(),
            label: d.clone(),
            is_main: false,
            is_active: *d == p.domain,
        });
    }
    let show_list = domain_options.len() > 1 || !p.domain.is_empty();
    let payload = templates::SettingsPostPayload {
        id: p.id.clone(),
        slug: p.slug.clone(),
        title: p.title.clone(),
        description: p.description.clone(),
        thumbnail: p.thumbnail.clone(),
        body_font: p.body_font.clone(),
        format: p.format.clone(),
        domain: p.domain.clone(),
        view_count: p.view_count,
        created_at: p.created_at.clone(),
        updated_at: p.updated_at.clone(),
    };
    let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    let body = templates::s(templates::SettingsT {
        post: payload,
        post_json: payload_json,
        edit_token: token.clone(),
        edit_url: format!("/{}/edit/{}", p.slug, token),
        main_domain: main_host(&s.cfg.base_url),
        is_claimed,
        can_delete,
        has_user: ctx.user.is_some(),
        visibility,
        has_password,
        domain_options,
        show_domain_list: show_list,
        show_domains: can_delete,
    });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        &title,
        slug_user(&ctx),
        "",
        body,
    ))
}

#[derive(Deserialize, Default)]
struct UpdateSettingsRequest {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    thumbnail: String,
    #[serde(default)]
    body_font: String,
    #[serde(default)]
    visibility: String,
    #[serde(default)]
    password: String,
}

async fn update_settings(
    s: &WorkerState,
    _: (),
    p: web::types::Path<SlugToken>,
    json_req: web::types::Json<UpdateSettingsRequest>,
) -> HttpResponse {
    let p = p.into_inner();
    let slug = p.slug;
    let token = p.token;
    let req = json_req.into_inner();
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return json_err(StatusCode::NOT_FOUND, "Invalid settings link"),
    };
    let mut new_slug = if req.slug.is_empty() {
        p.slug.clone()
    } else {
        req.slug.trim().to_string()
    };
    if new_slug != p.slug {
        if !crate::validate::slug_format(&new_slug).is_empty() {
            return json_err(
                StatusCode::BAD_REQUEST,
                "slug must contain only lowercase letters, numbers, and hyphens",
            );
        }
        let _pool = s.pool.clone();
        let (sg, dm) = (new_slug.clone(), p.domain.clone());
        let taken: bool = s
            .read(move |c| db::posts::is_slug_taken(c, &sg, &dm))
            .unwrap_or(true);
        if taken {
            return json_err(StatusCode::CONFLICT, "Slug already taken");
        }
    } else {
        new_slug = p.slug.clone();
    }
    if !crate::validate::visibility(&req.visibility).is_empty() {
        return json_err(
            StatusCode::BAD_REQUEST,
            "invalid visibility; must be public, unlisted, password, or private",
        );
    }
    if !crate::validate::body_font(&req.body_font).is_empty() {
        return json_err(
            StatusCode::BAD_REQUEST,
            "invalid body_font; must be sans or empty",
        );
    }
    if !crate::validate::post_password(&req.visibility, &req.password, !p.password_hash.is_empty())
        .is_empty()
    {
        return json_err(
            StatusCode::BAD_REQUEST,
            "password is required for password-protected posts",
        );
    }
    // Password hashing per v2 rules.
    let mut password_hash = p.password_hash.clone();
    match req.visibility.as_str() {
        "password" => {
            if !req.password.is_empty() && req.password != "-" {
                match auth::password::hash(&req.password) {
                    Ok(h) => password_hash = h,
                    Err(e) => return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
                }
            } else if password_hash.is_empty() {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    "password is required for password-protected posts",
                );
            }
        }
        "public" | "unlisted" | "private" if req.password == "-" => password_hash.clear(),
        _ => {}
    }
    let pool = s.pool.clone();
    let id = p.id.clone();
    let title = if req.title.is_empty() {
        p.title.clone()
    } else {
        req.title.clone()
    };
    let new_slug_resp = new_slug.clone();
    let res = db::write(&pool, move |c| {
        db::posts::update_settings(
            c,
            &id,
            &db::posts::SettingsUpdate {
                slug: &new_slug,
                title: &title,
                description: &req.description,
                thumbnail: &req.thumbnail,
                body_font: &req.body_font,
                visibility: if req.visibility.is_empty() {
                    &p.visibility
                } else {
                    &req.visibility
                },
                password_hash: &password_hash,
            },
        )
    })
    .await;
    match res {
        Ok(()) => json_ok(
            serde_json::json!({"success": true, "message": "Settings updated successfully", "new_slug": new_slug_resp}),
        ),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

// --- claim ---

async fn claim(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    slug: web::types::Path<String>,
    q: web::types::Query<HashMap<String, String>>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let slug = slug.into_inner();
    let q = q.into_inner();
    let token = q.get("token").cloned().unwrap_or_default();
    if token.is_empty() {
        return not_found_page(&ctx, StatusCode::BAD_REQUEST, "Invalid claim link.");
    }
    let _pool = s.pool.clone();
    let p = match post_by_slug_token(s, &slug, &token) {
        Ok(p) => p,
        Err(_) => return not_found_page(&ctx, StatusCode::NOT_FOUND, "Invalid claim link."),
    };
    // Quarantined posts cannot be claimed back to life (admin restores).
    if p.moderation_status == "quarantined" {
        return not_found_page(&ctx, StatusCode::NOT_FOUND, "Invalid claim link.");
    }
    let Some(uid) = ctx.user.as_ref().map(|u| u.id) else {
        let dest = format!("/register?next=/claim/{slug}?token={token}");
        return redirect(&dest, HeaderMap::new());
    };
    // Already claimed (by anyone): just go to the editor.
    if p.author_id.is_some() {
        return redirect(&format!("/{slug}/edit/{token}"), HeaderMap::new());
    }
    let pool = s.pool.clone();
    let id = p.id.clone();
    let _ = db::write(&pool, move |c| db::posts::claim(c, &id, uid)).await;
    audit::log(
        &s.cfg.db_path,
        "claim",
        &slug,
        &uid.to_string(),
        &client_ip(&ctx, s),
        &user_agent(&ctx),
    );
    redirect(&format!("/{slug}/edit/{token}"), HeaderMap::new())
}

// --- my posts ---

/// Visibility badge HTML (server-rendered so icons stay exact).
pub(crate) fn vis_badge(v: &str) -> String {
    let (label, icon, cls) = match v {
        "unlisted" => (
            "Unlisted",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"11\" height=\"11\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71\"/><path d=\"M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71\"/></svg>",
            "bg-amber-50 dark:bg-amber-500/10 text-amber-700 dark:text-amber-400 border-amber-200 dark:border-amber-500/20",
        ),
        "password" => (
            "Password",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"11\" height=\"11\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><rect width=\"18\" height=\"11\" x=\"3\" y=\"11\" rx=\"2\" ry=\"2\"/><path d=\"M7 11V7a5 5 0 0 1 10 0v4\"/></svg>",
            "bg-violet-50 dark:bg-violet-500/10 text-violet-700 dark:text-violet-400 border-violet-200 dark:border-violet-500/20",
        ),
        "private" => (
            "Private",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"11\" height=\"11\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49\"/><path d=\"M14.084 14.158a3 3 0 0 1-4.242-4.242\"/><path d=\"M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143\"/><path d=\"m2 2 20 20\"/></svg>",
            "bg-neutral-100 dark:bg-neutral-800 text-neutral-600 dark:text-neutral-400 border-neutral-200 dark:border-neutral-700",
        ),
        _ => (
            "Public",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"11\" height=\"11\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><circle cx=\"12\" cy=\"12\" r=\"10\"/><path d=\"M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20\"/><path d=\"M2 12h20\"/></svg>",
            "bg-emerald-50 dark:bg-emerald-500/10 text-emerald-700 dark:text-emerald-400 border-emerald-200 dark:border-emerald-500/20",
        ),
    };
    format!("<span class=\"inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-[11px] font-medium border backdrop-blur-sm {cls}\">{icon}{label}</span>")
}

/// "5m ago" style relative time (mirrors v2 formatRelative).
pub(crate) fn rel_time(sqlite_dt: &str) -> String {
    let now = now_secs();
    let t = parse_sqlite_ts(sqlite_dt).unwrap_or(now);
    let diff = now.saturating_sub(t);
    if diff < 60 {
        return "just now".to_string();
    }
    if diff < 3600 {
        return format!("{}m ago", diff / 60);
    }
    if diff < 86400 {
        return format!("{}h ago", diff / 3600);
    }
    let days = diff / 86400;
    if days < 7 {
        return format!("{days}d ago");
    }
    // Absolute fallback (SQLite has no tz name; render UTC date).
    templates::fmt_date(sqlite_dt)
}

fn parse_sqlite_ts(s: &str) -> Option<i64> {
    // "YYYY-MM-DD HH:MM:SS" UTC -> epoch. Manual math, no chrono.
    let (d, t) = s.split_once([' ', 'T'])?;
    let mut di = d.split('-');
    let (y, m, day): (i64, i64, i64) = (
        di.next()?.parse().ok()?,
        di.next()?.parse().ok()?,
        di.next()?.parse().ok()?,
    );
    let mut ti = t.split(':');
    let (hh, mm, ss): (i64, i64, i64) = (
        ti.next()?.parse().ok()?,
        ti.next().unwrap_or("0").parse().ok()?,
        ti.next().unwrap_or("0").parse().unwrap_or(0),
    );
    let days = days_since_epoch(y, m, day)?;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss)
}

fn days_since_epoch(y: i64, m: i64, d: i64) -> Option<i64> {
    if !(1970..=2100).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (y, m) = if m <= 2 { (y - 1, m + 12) } else { (y, m) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m - 3) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146097 + doe - 719468)
}

async fn my_posts(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let u = ctx.user.clone().unwrap();
    let _pool = s.pool.clone();
    let uid = u.id;
    let rows = s
        .read(move |c| db::posts::list_by_author(c, uid))
        .unwrap_or_default();
    let total_views: i64 = rows.iter().map(|r| r.view_count).sum();
    let items: Vec<templates::MyPostItem> = rows
        .iter()
        .map(|r| {
            let mut v = r.visibility.clone();
            if v.is_empty() {
                v = "public".to_string();
            }
            let title_or_untitled = if r.title.trim().is_empty() {
                "Untitled".to_string()
            } else {
                r.title.clone()
            };
            let fallback = if r.domain.is_empty() {
                format!("{}/{}", main_host(&s.cfg.base_url), r.slug)
            } else {
                format!("{}/{}", r.domain, r.slug)
            };
            let desc_or_fallback = if r.description.trim().is_empty() {
                fallback
            } else {
                r.description.clone()
            };
            templates::MyPostItem {
                id: r.id.clone(),
                slug: r.slug.clone(),
                title: r.title.clone(),
                title_or_untitled: title_or_untitled.clone(),
                title_attr: title_or_untitled,
                description: r.description.clone(),
                desc_or_fallback,
                thumbnail: r.thumbnail.clone(),
                format: r.format.clone(),
                status: r.status.clone(),
                visibility: v.clone(),
                vis_badge: vis_badge(&v),
                domain: r.domain.clone(),
                view_count: r.view_count,
                edit_token: r.edit_token.clone(),
                public_url: if r.domain.is_empty() {
                    format!("/{}", r.slug)
                } else {
                    format!("https://{}/{}", r.domain, r.slug)
                },
                search_text: format!("{} {}", r.title.to_lowercase(), r.slug.to_lowercase()),
                created_at: r.created_at.clone(),
                updated_at: r.updated_at.clone(),
                created_rfc: templates::fmt_rfc3339(&r.created_at),
                updated_rfc: templates::fmt_rfc3339(&r.updated_at),
                updated_rel: rel_time(&r.updated_at),
            }
        })
        .collect();
    // Edit tokens are bearer secrets: only the page owner (require_auth)
    // sees them, scoped to their own posts.
    let has_posts = !items.is_empty();
    let total_posts = items.len();
    let total_suffix = if total_posts == 1 {
        String::new()
    } else {
        "s".to_string()
    };
    let body = templates::s(templates::MyPostsT {
        items,
        has_posts,
        total_posts,
        total_suffix,
        total_views,
    });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "My Posts — SlugPost",
        slug_user(&ctx),
        "posts",
        body,
    ))
}

// --- author-guarded delete + domain move (dashboard / settings) ---

async fn destroy(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let Some(uid) = ctx.user.as_ref().map(|u| u.id) else {
        return json_err(StatusCode::UNAUTHORIZED, "Authentication required");
    };
    let _pool = s.pool.clone();
    let pid = id.clone();
    let post = s.read(move |c| db::posts::by_id(c, &pid)).unwrap_or(None);
    let Some(p) = post else {
        return json_err(StatusCode::NOT_FOUND, "Post not found");
    };
    // Quarantined posts are admin-owned until restored (author delete
    // would bypass the review queue).
    if p.moderation_status == "quarantined" {
        return json_err(StatusCode::NOT_FOUND, "Post not found");
    }
    let pool = s.pool.clone();
    let removed: bool = db::write(&pool, {
        let pid = id.clone();
        move |c| db::posts::delete_owned(c, &pid, uid)
    })
    .await
    .unwrap_or(false);
    if !removed {
        return json_err(StatusCode::NOT_FOUND, "Post not found");
    }
    audit::log(
        &s.cfg.db_path,
        "delete",
        &id,
        &uid.to_string(),
        &client_ip(&ctx, s),
        &user_agent(&ctx),
    );
    json_ok(serde_json::json!({"success": true, "message": "Post deleted successfully"}))
}

#[derive(Deserialize)]
struct MoveDomainRequest {
    #[serde(default)]
    domain: String,
}

async fn move_domain(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<String>,
    json_req: web::types::Json<MoveDomainRequest>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let req = json_req.into_inner();
    let Some(uid) = ctx.user.as_ref().map(|u| u.id) else {
        return json_err(StatusCode::UNAUTHORIZED, "Authentication required");
    };
    let dest = db::domains::normalize(&req.domain);
    if !dest.is_empty() {
        let _pool = s.pool.clone();
        let dd = dest.clone();
        let owner: Option<i64> = s
            .read(move |c| {
                Ok::<_, rusqlite::Error>(db::domains::by_host(c, &dd)?.map(|d| d.user_id))
            })
            .unwrap_or(None);
        match owner {
            None => {
                return json_err(
                    StatusCode::NOT_FOUND,
                    "Destination domain not found or not verified",
                )
            }
            Some(o) if o != uid => {
                return json_err(
                    StatusCode::FORBIDDEN,
                    "You do not own the destination domain",
                )
            }
            _ => {}
        }
    }
    let _pool = s.pool.clone();
    let pid = id.clone();
    let post = s.read(move |c| db::posts::by_id(c, &pid)).unwrap_or(None);
    let Some(p) = post else {
        return json_err(StatusCode::NOT_FOUND, "Post not found");
    };
    if p.author_id != Some(uid) {
        return json_err(StatusCode::FORBIDDEN, "you can only move your own posts");
    }
    let pool = s.pool.clone();
    let moved: bool = db::write(&pool, move |c| db::posts::move_domain(c, &id, &dest))
        .await
        .unwrap_or(false);
    if !moved {
        return json_err(
            StatusCode::CONFLICT,
            "Slug already taken in the destination domain; rename the post slug first",
        );
    }
    json_ok(serde_json::json!({"success": true}))
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use super::*;
    use ntex::http::StatusCode;

    fn body(slug: &str, extra: &str) -> String {
        format!(
            "{{\"content\":\"# Hi\\n\\nbody\",\"slug\":\"{slug}\",\"format\":\"markdown\"{extra}}}"
        )
    }

    #[test]
    fn extract_urls_unescapes_ampersands() {
        // Snapshot markup escapes & as &amp; in attributes; provenance
        // lookup must see the raw URL or credits/blocked checks miss.
        let html = r#"<img src="https://up.test/a.jpg?utm_source=x&amp;utm_campaign=y" alt="z"><img src='https://up.test/b.jpg'> text https://up.test/a.jpg?utm_source=x&amp;utm_campaign=y dup"#;
        let urls = extract_urls(html);
        assert_eq!(
            urls,
            vec![
                "https://up.test/a.jpg?utm_source=x&utm_campaign=y".to_string(),
                "https://up.test/b.jpg".to_string()
            ]
        );
    }

    #[test]
    fn inject_views_handles_expanding_lowercase() {
        // 'İ' lowercases to two chars (byte-length change): an index taken
        // from the lowercased copy lands mid-character in the original and
        // used to panic (prod: Turkish spam posts -> HTTP 500).
        let out = inject_views("<html><body>İyi günler</body></html>".to_string(), "iyi");
        assert!(out.contains("data-slug=\"iyi\""), "{out}");
        assert!(out.ends_with("</body></html>"), "{out}");
        // No </body> -> untouched; uppercase </BODY> still found.
        assert_eq!(inject_views("<p>x</p>".to_string(), "x"), "<p>x</p>");
        let up = inject_views("<BODY>x</BODY>".to_string(), "x");
        assert!(up.contains("data-slug=\"x\""), "{up}");
    }

    async fn publish_anon(t: &mut testsupport::T, slug: &str) -> (StatusCode, serde_json::Value) {
        let (s, _, b) = t.post_json("/publish", &body(slug, "")).await;
        (s, serde_json::from_str(&b).unwrap())
    }

    #[ntex::test]
    async fn publish_page_renders() {
        let mut t = testsupport::T::new(true).await;
        let (s, b) = t.get("/publish").await;
        assert!(
            s == StatusCode::OK && b.contains("New Post") && b.contains("id=\"content\""),
            "{b}"
        );
        assert!(
            b.contains("csrf-token") && b.contains("/static/publish.js"),
            "{b}"
        );
        // AI entry point renders for everyone; the gate inside decides
        // between login / add-provider / the edit modal by has_user.
        assert!(
            b.contains("data-has-user=\"false\"") && b.contains("aria-label=\"AI edit\""),
            "{b}"
        );
        // No domains for a fresh user: no dropdown.
        let mut t = testsupport::T::login("pub@t.id").await;
        let (s, b) = t.get("/publish").await;
        assert!(s == StatusCode::OK && !b.contains("Publish to"), "{b}");
        assert!(b.contains("data-has-user=\"true\""), "{b}");
        // With a verified domain the dropdown appears.
        let pool = t.state.pool.clone();
        db::write(&pool, |c| db::domains::create(c, "blog.example.com", 1))
            .await
            .unwrap();
        let (s, b) = t.get("/publish").await;
        assert!(
            s == StatusCode::OK && b.contains("Publish to") && b.contains("blog.example.com"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn form_publish_anon_flow() {
        let mut t = testsupport::T::new(true).await;
        let (s, v) = publish_anon(&mut t, "hello-world").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["success"], true);
        assert_eq!(v["slug"], "hello-world");
        assert_eq!(v["public_url"], "/hello-world");
        let token = v["edit_token"].as_str().unwrap();
        assert_eq!(token.len(), 32);
        assert_eq!(v["edit_url"], format!("/hello-world/edit/{token}"));
        // View renders markdown with title + excerpt + meta.
        let (s, b) = t.get("/hello-world").await;
        assert!(s == StatusCode::OK && b.contains("<h1>Hi</h1>"), "{b}");
        assert!(b.contains("post-excerpt") || b.contains("body"), "{b}");
        assert!(
            b.contains("og-image.webp") && b.contains("canonical"),
            "{b}"
        );
        // Renders carry the beacon marker + live-count hook; rendering
        // itself no longer counts (edge-cached pages never reach origin).
        assert!(
            b.contains("/static/views.js")
                && b.contains("data-slug=\"hello-world\"")
                && b.contains("data-view-count"),
            "{b}"
        );
        let n: i64 = testsupport::q(
            &t.state,
            "SELECT view_count FROM posts WHERE slug='hello-world'",
        )
        .await;
        assert_eq!(n, 0, "render must not increment, got {n}");
        // Beacon counts: first hit 1, second 2, unknown slug 404s.
        let (s, _, b) = t.post_json("/api/views/hello-world", "{}").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b.matches("\"view_count\":1").count(), 1, "{b}");
        let (s, _, b) = t.post_json("/api/views/hello-world", "{}").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("\"view_count\":2"), "{b}");
        let (s, _, _) = t.post_json("/api/views/no-such-post", "{}").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Success page shows both links (no claim box for anon).
        let (s, b) = t
            .get(&format!("/success?slug=hello-world&token={token}"))
            .await;
        assert!(s == StatusCode::OK && b.contains("Post published"), "{b}");
        assert!(
            b.contains("/hello-world/edit/") && !b.contains("Claim this post"),
            "{b}"
        );
        // Bare /success redirects home.
        let (s, h, _) = t.get_full("/success").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/");
    }

    #[ntex::test]
    async fn publish_validation() {
        // Authenticated (50/hr budget): validation failures also consume
        // quota, like v2 where the limiter middleware runs first.
        let mut t = testsupport::T::login("val@t.id").await;
        let (s, _, b) = t
            .post_json("/publish", "{\"content\":\"\",\"slug\":\"x\"}")
            .await;
        assert!(
            s == StatusCode::BAD_REQUEST && b.contains("content is required"),
            "{b}"
        );
        let (s, _, b) = t
            .post_json("/publish", "{\"content\":\"hi\",\"slug\":\"\"}")
            .await;
        assert!(
            s == StatusCode::BAD_REQUEST && b.contains("slug is required"),
            "{b}"
        );
        let (s, _, b) = t
            .post_json("/publish", "{\"content\":\"hi\",\"slug\":\"BAD!\"}")
            .await;
        assert!(
            s == StatusCode::BAD_REQUEST && b.contains("lowercase"),
            "{b}"
        );
        let (s, _, b) = t
            .post_json(
                "/publish",
                "{\"content\":\"hi\",\"slug\":\"ok-one\",\"format\":\"pdf\"}",
            )
            .await;
        assert!(
            s == StatusCode::BAD_REQUEST && b.contains("invalid format"),
            "{b}"
        );
        // Same slug is taken (global namespace).
        publish_anon(&mut t, "taken-slug").await;
        let (s, _, b) = t.post_json("/publish", &body("taken-slug", "")).await;
        assert!(
            s == StatusCode::CONFLICT && b.contains("already taken"),
            "{b}"
        );
        // Missing post is 404.
        let (s, b) = t.get("/nope").await;
        assert!(
            s == StatusCode::NOT_FOUND && b.contains("Post not found"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn api_publish_auto_slug() {
        let mut t = testsupport::T::login("api@t.id").await;
        let (s, h, b) = {
            let r = t
                .post_json("/api/publish", "{\"content\":\"# Auto Title\\n\\nbody\"}")
                .await;
            (r.0, r.1, r.2)
        };
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "application/json");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["success"], true);
        assert_eq!(v["post"]["slug"], "auto-title");
        assert_eq!(v["post"]["title"], "Auto Title");
        assert_eq!(v["post"]["author_id"], 1);
        // Second publish with the same title gets a suffixed slug.
        let (s, _, b) = t
            .post_json("/api/publish", "{\"content\":\"# Auto Title\\n\\nmore\"}")
            .await;
        assert_eq!(s, StatusCode::CREATED);
        let v2: serde_json::Value = serde_json::from_str(&b).unwrap();
        let s2 = v2["post"]["slug"].as_str().unwrap();
        assert!(
            s2.starts_with("auto-title-") && s2.len() > "auto-title-".len(),
            "{s2}"
        );
        // Custom domain without ownership fails for anon; works for owner.
        let mut a = testsupport::T::new(true).await;
        let (s, _, b) = a
            .post_json(
                "/api/publish",
                "{\"content\":\"x\",\"slug\":\"d1\",\"domain\":\"blog.example.com\"}",
            )
            .await;
        assert!(s == StatusCode::UNAUTHORIZED, "{b}");
        let pool = t.state.pool.clone();
        db::write(&pool, |c| db::domains::create(c, "blog.example.com", 1))
            .await
            .unwrap();
        let (s, _, b) = t
            .post_json(
                "/api/publish",
                "{\"content\":\"x\",\"slug\":\"d1\",\"domain\":\"blog.example.com\"}",
            )
            .await;
        assert_eq!(s, StatusCode::CREATED);
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["post"]["public_url"], "https://blog.example.com/d1");
        // Main-namespace lookup ignores domain posts.
        let (s, _) = t.get("/d1").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[ntex::test]
    async fn check_slug_and_preview() {
        let mut t = testsupport::T::new(true).await;
        let (s, b) = t.get_json("/api/check-slug/ok-slug-1").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            b.contains("\"available\":true") && b.contains("available"),
            "{b}"
        );
        publish_anon(&mut t, "ok-slug-1").await;
        let (s, b) = t.get_json("/api/check-slug/ok-slug-1").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            b.contains("\"available\":false") && b.contains("already taken"),
            "{b}"
        );
        let (s, b) = t.get_json("/api/check-slug/BAD").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            b.contains("\"available\":false") && b.contains("lowercase"),
            "{b}"
        );
        let (s, b) = t
            .get_json("/api/check-slug/ok-slug-1?domain=blog.example.com")
            .await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("\"available\":true"), "{b}");
        // Preview renders + returns highlight CSS for both themes.
        let (s, _, b) = t
            .post_json(
                "/api/preview",
                "{\"content\":\"# T\\n\\n```rust\\nfn a(){}\\n```\",\"format\":\"markdown\"}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            b.contains("hlcode") && b.contains("chroma_css") && b.contains("tok-"),
            "{b}"
        );
        let (s, _, b) = t
            .post_json(
                "/api/preview",
                "{\"content\":\"<h1>Raw</h1>\",\"format\":\"html\"}",
            )
            .await;
        assert!(s == StatusCode::OK && b.contains("<h1>Raw</h1>"), "{b}");
        let (s, _, _) = t.post_json("/api/preview", "{\"content\":\"\"}").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[ntex::test]
    async fn visibility_gates() {
        let mut t = testsupport::T::login("vis@t.id").await;
        // Private: anon 404, author 200.
        let (s, v) = publish_anon(&mut t, "priv-post").await;
        assert_eq!(s, StatusCode::OK);
        let id: String =
            testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='priv-post'").await;
        let pool = t.state.pool.clone();
        let id2 = id.clone();
        db::write(&pool, move |c| {
            db::posts::update_settings(
                c,
                &id2,
                &db::posts::SettingsUpdate {
                    slug: "priv-post",
                    title: "P",
                    description: "secret dek",
                    thumbnail: "",
                    body_font: "",
                    visibility: "private",
                    password_hash: "",
                },
            )
        })
        .await
        .unwrap();
        let (s, b) = t.get("/priv-post").await;
        assert!(s == StatusCode::OK && b.contains("noindex"), "{b}");
        let mut anon = testsupport::T::anon(&t.state).await;
        let (s, _) = anon.get("/priv-post").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let _ = v;
        // Password: prompt page, wrong 401, correct sets cookie then 200.
        let (s, v) = publish_anon(&mut t, "pw-post").await;
        assert_eq!(s, StatusCode::OK);
        let hash = crate::auth::password::hash("s3cret").unwrap();
        let pool = t.state.pool.clone();
        let id: String =
            testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='pw-post'").await;
        db::write(&pool, move |c| {
            db::posts::update_settings(
                c,
                &id,
                &db::posts::SettingsUpdate {
                    slug: "pw-post",
                    title: "PW",
                    description: "",
                    thumbnail: "",
                    body_font: "",
                    visibility: "password",
                    password_hash: &hash,
                },
            )
        })
        .await
        .unwrap();
        let (s, b) = anon.get("/pw-post").await;
        assert!(
            s == StatusCode::OK && b.contains("Password required"),
            "{b}"
        );
        let (s, _, b) = anon
            .post_json("/pw-post/password", "{\"password\":\"nope\"}")
            .await;
        assert!(
            s == StatusCode::UNAUTHORIZED && b.contains("Incorrect"),
            "{b}"
        );
        let (s, h, _) = anon
            .post_json("/pw-post/password", "{\"password\":\"s3cret\"}")
            .await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            h.get_all(header::SET_COOKIE)
                .any(|v| v.to_str().unwrap().contains("post_pw_pw-post")),
            "{h:?}"
        );
        let (s, b) = anon.get("/pw-post").await;
        assert!(s == StatusCode::OK && b.contains("PW"), "{b}");
        let _ = v;
    }

    #[ntex::test]
    async fn anon_post_views_are_shared_cached() {
        // Anonymous public views may be edge-cached (the site's CF rule
        // bypasses on slugpost_session); logged-in views stay private and
        // password posts never cache — even unlocked, the full content
        // must not leak to a shared cache.
        let mut t = testsupport::T::new(true).await;
        let (s, _) = publish_anon(&mut t, "cache-me").await;
        assert_eq!(s, StatusCode::OK);
        let (_, h, b) = t.get_full("/cache-me").await;
        assert!(b.contains("<h1>Hi</h1>"), "{b}");
        assert_eq!(
            h.get("cache-control").unwrap(),
            "public, max-age=60, s-maxage=300"
        );
        // No Set-Cookie on a shared-cacheable response, or the edge
        // refuses to store it (first-pageview BYPASS).
        assert!(h.get("set-cookie").is_none(), "{h:?}");
        let mut u = testsupport::T::login("cached@t.id").await;
        // Fresh login state, same shared DB? No — login has its own DB.
        // Publish there too so the slug exists for the logged-in viewer.
        let (s, _) = publish_anon(&mut u, "cache-me").await;
        assert_eq!(s, StatusCode::OK);
        let (_, h, _) = u.get_full("/cache-me").await;
        assert_eq!(h.get("cache-control").unwrap(), "private, no-store");
    }

    #[ntex::test]
    async fn password_post_views_never_cache() {
        let mut t = testsupport::T::new(true).await;
        let (s, _) = publish_anon(&mut t, "cache-pw").await;
        assert_eq!(s, StatusCode::OK);
        let hash = crate::auth::password::hash("s3cret").unwrap();
        let pool = t.state.pool.clone();
        let id: String =
            testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='cache-pw'").await;
        db::write(&pool, move |c| {
            db::posts::update_settings(
                c,
                &id,
                &db::posts::SettingsUpdate {
                    slug: "cache-pw",
                    title: "PW",
                    description: "",
                    thumbnail: "",
                    body_font: "",
                    visibility: "password",
                    password_hash: &hash,
                },
            )
        })
        .await
        .unwrap();
        // Gate page: no-store.
        let (_, h, _) = t.get_full("/cache-pw").await;
        assert_eq!(h.get("cache-control").unwrap(), "private, no-store");
        // Unlocked view (cookie jar keeps post_pw): still no-store.
        let (s, _, _) = t
            .post_json("/cache-pw/password", "{\"password\":\"s3cret\"}")
            .await;
        assert_eq!(s, StatusCode::OK);
        let (_, h, b) = t.get_full("/cache-pw").await;
        assert!(b.contains("PW"), "{b}");
        assert_eq!(h.get("cache-control").unwrap(), "private, no-store");
    }

    #[ntex::test]
    async fn quarantined_locked_for_owners() {
        // Token-gated links die with the quarantine: the owner cannot
        // edit, retitle, claim, or delete their way back to public.
        // Only an admin restore re-opens them.
        let mut t = testsupport::T::new(true).await;
        let (s, v) = publish_anon(&mut t, "locked-post").await;
        assert_eq!(s, StatusCode::OK);
        let token = v["edit_token"].as_str().unwrap().to_string();
        let id: String =
            testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='locked-post'").await;
        // Sanity: links work while pending.
        let (s, _) = t.get(&format!("/locked-post/edit/{token}")).await;
        assert_eq!(s, StatusCode::OK);
        // Quarantine (as the worker would on a confident hit).
        let pool = t.state.pool.clone();
        let iid = id.clone();
        db::write(&pool, move |c| {
            db::posts::set_verdict(c, &iid, "quarantined", "spam", "x")
        })
        .await
        .unwrap();
        // Public surface gone (view + beacon).
        let (s, _) = t.get("/locked-post").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = t.post_json("/api/views/locked-post", "{}").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Token surface gone (read + write, editor + settings).
        let (s, _) = t.get(&format!("/locked-post/edit/{token}")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = t.get(&format!("/locked-post/settings/{token}")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = t
            .post_json(
                &format!("/locked-post/edit/{token}"),
                "{\"content\":\"# H\\n\\nhi\"}",
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = t
            .post_json(
                &format!("/locked-post/settings/{token}"),
                "{\"slug\":\"locked-post\"}",
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[ntex::test]
    async fn quarantined_claim_and_delete_blocked() {
        // Same DB, two sessions: anon publisher + logged-in claimer.
        let mut owner = testsupport::T::login("lockowner@t.id").await;
        let mut anon = testsupport::T::anon(&owner.state).await;
        let (s, v) = publish_anon(&mut anon, "lock-claim").await;
        assert_eq!(s, StatusCode::OK);
        let token = v["edit_token"].as_str().unwrap().to_string();
        let id: String =
            testsupport::q(&owner.state, "SELECT id FROM posts WHERE slug='lock-claim'").await;
        let pool = owner.state.pool.clone();
        let iid = id.clone();
        db::write(&pool, move |c| {
            db::posts::set_verdict(c, &iid, "quarantined", "spam", "x")
        })
        .await
        .unwrap();
        // Claim does not resurrect it (404 page, not a redirect).
        let (s, b) = owner.get(&format!("/claim/lock-claim?token={token}")).await;
        assert!(
            s == StatusCode::NOT_FOUND && b.contains("Invalid claim link"),
            "{b}"
        );
        // Author-owned quarantine cannot be self-deleted either.
        let mut mine = testsupport::T::login("lockmine@t.id").await;
        let (s, _) = publish_anon(&mut mine, "lock-mine").await;
        assert_eq!(s, StatusCode::OK);
        let mid: String =
            testsupport::q(&mine.state, "SELECT id FROM posts WHERE slug='lock-mine'").await;
        let pool = mine.state.pool.clone();
        let midc = mid.clone();
        db::write(&pool, move |c| {
            db::posts::set_verdict(c, &midc, "quarantined", "spam", "x")
        })
        .await
        .unwrap();
        let (s, _, b) = mine.post(&format!("/api/posts/{mid}/delete"), "").await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("not found"), "{b}");
    }

    #[ntex::test]
    async fn view_beacon_skips_private_and_locked() {
        // Private posts and locked password posts never count via the
        // beacon (404 hides existence; unlocked views do count).
        let mut t = testsupport::T::new(true).await;
        let (s, _) = publish_anon(&mut t, "beacon-priv").await;
        assert_eq!(s, StatusCode::OK);
        let pool = t.state.pool.clone();
        let id: String =
            testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='beacon-priv'").await;
        db::write(&pool, move |c| {
            db::posts::update_settings(
                c,
                &id,
                &db::posts::SettingsUpdate {
                    slug: "beacon-priv",
                    title: "P",
                    description: "",
                    thumbnail: "",
                    body_font: "",
                    visibility: "private",
                    password_hash: "",
                },
            )
        })
        .await
        .unwrap();
        let (s, _, _) = t.post_json("/api/views/beacon-priv", "{}").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = publish_anon(&mut t, "beacon-pw").await;
        assert_eq!(s, StatusCode::OK);
        let hash = crate::auth::password::hash("s3cret").unwrap();
        let pool = t.state.pool.clone();
        let id: String =
            testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='beacon-pw'").await;
        db::write(&pool, move |c| {
            db::posts::update_settings(
                c,
                &id,
                &db::posts::SettingsUpdate {
                    slug: "beacon-pw",
                    title: "PW",
                    description: "",
                    thumbnail: "",
                    body_font: "",
                    visibility: "password",
                    password_hash: &hash,
                },
            )
        })
        .await
        .unwrap();
        let (s, _, _) = t.post_json("/api/views/beacon-pw", "{}").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = t
            .post_json("/beacon-pw/password", "{\"password\":\"s3cret\"}")
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, b) = t.post_json("/api/views/beacon-pw", "{}").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("\"view_count\":1"), "{b}");
    }

    #[ntex::test]
    async fn views_tracker_injected_all_formats() {
        // Markdown, builder, and raw-HTML renders all carry the same
        // tracker tag right before </body>; fragments without one are
        // left byte-identical.
        let mut t = testsupport::T::new(true).await;
        for slug in ["fmt-raw", "fmt-builder", "fmt-frag"] {
            let (s, _) = publish_anon(&mut t, slug).await;
            assert_eq!(s, StatusCode::OK);
        }
        let pool = t.state.pool.clone();
        db::write(&pool, move |c| {
            c.execute("UPDATE posts SET format='html', content='<html><body><h1>R</h1></body></html>' WHERE slug='fmt-raw'", [])?;
            c.execute("UPDATE posts SET format='builder', content='{\"doc\":1}' WHERE slug='fmt-builder'", [])?;
            c.execute("UPDATE posts SET format='html', content='<h1>No body tag</h1>' WHERE slug='fmt-frag'", [])?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        for slug in ["fmt-raw", "fmt-builder"] {
            let (s, b) = t.get(&format!("/{slug}")).await;
            assert_eq!(s, StatusCode::OK, "{slug}");
            assert!(
                b.contains("/static/views.js") && b.contains(&format!("data-slug=\"{slug}\"")),
                "{slug}: {b:.300}"
            );
            let close = b.find("</body").unwrap();
            assert!(b[..close].ends_with("</script>"), "{slug}");
        }
        let (s, b) = t.get("/fmt-frag").await;
        assert_eq!(s, StatusCode::OK);
        assert!(!b.contains("views.js"), "{b:.200}");
    }

    #[ntex::test]
    async fn html_posts_serve_raw_without_csp() {
        let mut t = testsupport::T::new(true).await;
        let (s, _, _) =
            t.post_json("/publish", "{\"content\":\"<h1>Raw</h1><script>alert(1)</script>\",\"slug\":\"raw-one\",\"format\":\"html\"}").await;
        assert_eq!(s, StatusCode::OK);
        let (s, h, b) = t.get_full("/raw-one").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("<h1>Raw</h1><script>alert(1)</script>"), "{b}");
        assert!(
            h.get("content-security-policy").is_none(),
            "raw HTML posts bypass CSP like v2"
        );
    }

    #[ntex::test]
    async fn publish_rate_limited() {
        let mut t = testsupport::T::new(true).await;
        for i in 0..5 {
            let (s, _) = publish_anon(&mut t, &format!("rl-{i}")).await;
            assert_eq!(s, StatusCode::OK);
        }
        let (s, b) = publish_anon(&mut t, "rl-5").await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            b["error"]
                .as_str()
                .unwrap()
                .contains("Sign in to raise your limit"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn publish_binary_content_rejected() {
        let mut t = testsupport::T::new(true).await;
        // PNG-as-text abuse: raw byte values as chars, repeated.
        let bin: String = (0u8..=255)
            .map(|b| b as char)
            .collect::<String>()
            .repeat(40);
        let payload = serde_json::json!({"content": bin, "slug": "bin-spam", "format": "markdown"})
            .to_string();
        let (s, _, b) = t.post_json("/publish", &payload).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
        assert!(b.contains("binary"), "{b}");
        let n: i64 =
            testsupport::q(&t.state, "SELECT COUNT(*) FROM posts WHERE slug='bin-spam'").await;
        assert_eq!(n, 0);
        // The edit path rejects binary too (can't smuggle it in afterwards).
        let (_id, token) = publish_owned(&mut t, "bin-edit").await;
        let payload2 = serde_json::json!({"content": bin, "format": "markdown"}).to_string();
        let (s, _, b) = t
            .post_json(&format!("/bin-edit/edit/{token}"), &payload2)
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
        let body: String =
            testsupport::q(&t.state, "SELECT content FROM posts WHERE slug='bin-edit'").await;
        assert!(body.contains("# Hi"), "{body}");
    }

    #[ntex::test]
    async fn main_host_parsing() {
        assert_eq!(super::main_host("https://slugpost.com"), "slugpost.com");
        assert_eq!(super::main_host("http://localhost:8080"), "localhost:8080");
        assert_eq!(super::main_host("https://example.com/a/b"), "example.com");
        assert_eq!(super::main_host(""), "");
    }

    async fn publish_owned(t: &mut testsupport::T, slug: &str) -> (String, String) {
        let (s, v) = publish_anon(t, slug).await;
        assert_eq!(s, StatusCode::OK);
        let token = v["edit_token"].as_str().unwrap().to_string();
        (v["post_id"].as_str().unwrap().to_string(), token)
    }

    #[ntex::test]
    async fn edit_page_and_update() {
        let mut t = testsupport::T::login("ed@t.id").await;
        let (_id, token) = publish_owned(&mut t, "edit-me").await;
        // Markdown post gets the markdown editor shell.
        let (s, b) = t.get("/edit-me/edit/invalidtoken1234567890123456").await;
        assert!(
            s == StatusCode::NOT_FOUND && b.contains("Invalid edit link"),
            "{b}"
        );
        let (s, b) = t.get(&format!("/edit-me/edit/{token}")).await;
        assert!(
            s == StatusCode::OK && b.contains("editor-host") && b.contains("id=\"editor-host\""),
            "{b}"
        );
        assert!(b.contains("/static/edit.js") && b.contains("Save"), "{b}");
        // Update content + title re-extract.
        let (s, _, b) = t
            .post_json(
                &format!("/edit-me/edit/{token}"),
                "{\"content\":\"# New Title\\n\\nbody two\",\"format\":\"markdown\"}",
            )
            .await;
        assert!(s == StatusCode::OK && b.contains("updated"), "{b}");
        let title: String =
            testsupport::q(&t.state, "SELECT title FROM posts WHERE slug='edit-me'").await;
        assert_eq!(title, "New Title");
        // Bad updates.
        let (s, _, _) = t
            .post_json(&format!("/edit-me/edit/{token}"), "{\"content\":\"\"}")
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = t
            .post_json(
                &format!("/edit-me/edit/{token}"),
                "{\"content\":\"x\",\"format\":\"pdf\"}",
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // HTML post gets the dark IDE editor.
        let (s, _) = publish_anon(&mut t, "html-one").await;
        assert_eq!(s, StatusCode::OK);
        let id: String =
            testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='html-one'").await;
        let pool = t.state.pool.clone();
        db::write(&pool, move |c| {
            db::posts::update_content(
                c,
                &id,
                &db::posts::ContentUpdate {
                    content: "<h1>H</h1>",
                    title: "H",
                    format: "html",
                    slug: "html-one",
                    status: "published",
                    scheduled_at: None,
                    expires_at: None,
                    builder_doc: "",
                    builder_fonts: "",
                },
            )
        })
        .await
        .unwrap();
        let tok: String = testsupport::q(
            &t.state,
            "SELECT edit_token FROM posts WHERE slug='html-one'",
        )
        .await;
        let (s, b) = t.get(&format!("/html-one/edit/{tok}")).await;
        assert!(
            s == StatusCode::OK
                && b.contains("bg-[#282c34]")
                && b.contains("/static/html_editor.js"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn settings_page_and_update() {
        let mut t = testsupport::T::login("set@t.id").await;
        let (_id, token) = publish_owned(&mut t, "set-me").await;
        let (s, b) = t.get("/set-me/settings/badtoken00000000000000000000").await;
        assert!(
            s == StatusCode::NOT_FOUND && b.contains("Invalid settings link"),
            "{b}"
        );
        let (s, b) = t.get(&format!("/set-me/settings/{token}")).await;
        assert!(
            s == StatusCode::OK && b.contains("Post Settings") && b.contains("/static/settings.js"),
            "{b}"
        );
        assert!(
            b.contains("Claimed") && b.contains("Delete this post"),
            "{b}"
        );
        // Update title + description.
        let (s, _, b) = t
            .post_json(
                &format!("/set-me/settings/{token}"),
                "{\"title\":\"T2\",\"description\":\"D2\",\"visibility\":\"unlisted\"}",
            )
            .await;
        assert!(s == StatusCode::OK && b.contains("new_slug"), "{b}");
        let v: String =
            testsupport::q(&t.state, "SELECT visibility FROM posts WHERE slug='set-me'").await;
        assert_eq!(v, "unlisted");
        // Rename slug: view moves, old 404s.
        let (s, _, b) = t
            .post_json(
                &format!("/set-me/settings/{token}"),
                "{\"slug\":\"set-me-2\"}",
            )
            .await;
        assert!(s == StatusCode::OK && b.contains("set-me-2"), "{b}");
        let (s, _) = t.get("/set-me").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, b) = t.get("/set-me-2").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("noindex"), "{b}");
        // Slug taken + bad slug + bad visibility.
        publish_anon(&mut t, "other-one").await;
        let (s, _, _) = t
            .post_json(
                &format!("/set-me-2/settings/{token}"),
                "{\"slug\":\"other-one\"}",
            )
            .await;
        assert_eq!(s, StatusCode::CONFLICT);
        let (s, _, _) = t
            .post_json(&format!("/set-me-2/settings/{token}"), "{\"slug\":\"BAD\"}")
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = t
            .post_json(
                &format!("/set-me-2/settings/{token}"),
                "{\"visibility\":\"nope\"}",
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // Password protect then clear.
        let (s, _, _) = t
            .post_json(
                &format!("/set-me-2/settings/{token}"),
                "{\"visibility\":\"password\"}",
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = t
            .post_json(
                &format!("/set-me-2/settings/{token}"),
                "{\"visibility\":\"password\",\"password\":\"pw123\"}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = t.get("/set-me-2").await;
        assert!(
            s == StatusCode::OK && b.contains("Password required"),
            "{b}"
        );
        let (s, _, _) = t
            .post_json(
                &format!("/set-me-2/settings/{token}"),
                "{\"visibility\":\"public\",\"password\":\"-\"}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = t.get("/set-me-2").await;
        assert_eq!(s, StatusCode::OK);
    }

    #[ntex::test]
    async fn site_theme_and_body_font() {
        let mut t = testsupport::T::login("theme@t.id").await;
        let (_id, token) = publish_owned(&mut t, "themed").await;
        // Default: paper site theme, theme-default body typeface.
        let (s, b) = t.get("/themed").await;
        assert!(
            s == StatusCode::OK
                && b.contains("<html lang=\"en\" data-site=\"paper\" data-bodyfont=\"\">"),
            "{b}"
        );
        // Invalid body_font rejected.
        let (s, _, _) = t
            .post_json(
                &format!("/themed/settings/{token}"),
                "{\"body_font\":\"serif\"}",
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // Sans body + clean site theme render as attributes.
        let (s, _, b) = t
            .post_json(
                &format!("/themed/settings/{token}"),
                "{\"body_font\":\"sans\"}",
            )
            .await;
        assert!(s == StatusCode::OK, "{b}");
        let (s, _, b) = t
            .post_json("/setting/profile", "{\"theme\":\"clean\"}")
            .await;
        assert!(s == StatusCode::OK, "{b}");
        let (s, b) = t.get("/themed").await;
        assert!(
            s == StatusCode::OK
                && b.contains("<html lang=\"en\" data-site=\"clean\" data-bodyfont=\"sans\">"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn my_posts_lists_owned() {
        let mut t = testsupport::T::login("mp@t.id").await;
        let (s, b) = t.get("/my-posts").await;
        assert!(s == StatusCode::OK && b.contains("No posts yet"), "{b}");
        publish_owned(&mut t, "mp-one").await;
        publish_owned(&mut t, "mp-two").await;
        let (s, b) = t.get("/my-posts").await;
        assert!(
            s == StatusCode::OK && b.contains("2 posts") && b.contains("mp-one"),
            "{b}"
        );
        assert!(
            b.contains("total views") || b.contains("total Views") || b.contains("views"),
            "{b}"
        );
        // Anon bounces to login.
        let mut anon = testsupport::T::anon(&t.state).await;
        let (s, h, _) = anon.get_full("/my-posts").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/login");
    }

    #[ntex::test]
    async fn claim_flow() {
        let mut anon = testsupport::T::new(true).await;
        let (s, v) = publish_anon(&mut anon, "claim-me").await;
        assert_eq!(s, StatusCode::OK);
        let token = v["edit_token"].as_str().unwrap().to_string();
        // Anon claim redirects to register with return URL.
        let (s, h, _) = anon
            .get_full(&format!("/claim/claim-me?token={token}"))
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert!(
            h.get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("/register?next="),
            "{h:?}"
        );
        // Bad token 404s.
        let (s, _) = anon.get("/claim/claim-me?token=bad").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Authed claim assigns + redirects to editor (same DB: register on
        // the anon client's state, since T::login makes a fresh DB).
        let mut t = testsupport::T::anon(&anon.state).await;
        let (s, _, _) = t
            .post("/register", "email=claim%40t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (raw, hash) = crate::auth::token::new_token();
        let pool = t.state.pool.clone();
        db::write(&pool, move |c| {
            let uid: i64 =
                c.query_row("SELECT id FROM users WHERE email='claim@t.id'", [], |r| {
                    r.get(0)
                })?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _) = t.get(&format!("/verify?token={raw}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, _, _) = t
            .post("/login", "email=claim%40t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, h, _) = t.get_full(&format!("/claim/claim-me?token={token}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(
            h.get(header::LOCATION).unwrap(),
            &format!("/claim-me/edit/{token}")
        );
        let owner: Option<i64> = testsupport::q(
            &t.state,
            "SELECT author_id FROM posts WHERE slug='claim-me'",
        )
        .await;
        assert!(owner.is_some());
        // Re-claim is idempotent (already claimed -> editor).
        let (s, _, _) = t.get_full(&format!("/claim/claim-me?token={token}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        // Logged-in user's own my-posts now lists it with working edit links.
        let (s, b) = t.get("/my-posts").await;
        assert!(
            s == StatusCode::OK && b.contains(&format!("/claim-me/edit/{token}")),
            "{b}"
        );
        // Author can delete; anon/other cannot.
        let id: String =
            testsupport::q(&t.state, "SELECT id FROM posts WHERE slug='claim-me'").await;
        let (s, _, _) = anon.post_json(&format!("/api/posts/{id}/delete"), "").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _, b) = t.post_json(&format!("/api/posts/{id}/delete"), "").await;
        assert!(s == StatusCode::OK && b.contains("deleted"), "{b}");
        let (s, _) = t.get("/claim-me").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[ntex::test]
    async fn visual_builder_guards() {
        let mut t = testsupport::T::new(true).await;
        // bad token 404s
        let (s, _) = t.get("/x/visual/nope").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // markdown posts redirect to the code editor
        let mut t = testsupport::T::login("vb@t.id").await;
        let (s, _, _) = t.post_json("/publish", &body("vb-md", "")).await;
        assert_eq!(s, StatusCode::OK);
        let tok: String =
            testsupport::q(&t.state, "SELECT edit_token FROM posts WHERE slug='vb-md'").await;
        let (s, h, _) = t.get_full(&format!("/vb-md/visual/{tok}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get("location").unwrap(), &format!("/vb-md/edit/{tok}"));
        // html posts render the builder
        let (s, _, _) = t
            .post_json(
                "/publish",
                "{\"content\":\"<h1>Hi</h1>\",\"slug\":\"vb-html\",\"format\":\"html\"}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let tok: String = testsupport::q(
            &t.state,
            "SELECT edit_token FROM posts WHERE slug='vb-html'",
        )
        .await;
        let (s, b) = t.get(&format!("/vb-html/visual/{tok}")).await;
        assert!(
            s == StatusCode::OK && b.contains("Visual Builder") && b.contains("visual_builder.js"),
            "{b}"
        );
    }

    fn builder_publish_body_slug(title: &str, slug: &str) -> String {
        let v: serde_json::Value = serde_json::from_str(&builder_publish_body(title)).unwrap();
        let mut m = v.as_object().unwrap().clone();
        m["page"] = serde_json::json!({"title": title, "slug": slug});
        serde_json::Value::Object(m).to_string()
    }

    fn builder_publish_body(title: &str) -> String {
        let doc = serde_json::json!({"sections": [{"id": "s1", "kind": "hero", "name": "Hero", "hidden": false, "content": {"title": "Hi"}, "items": [], "style": {"palette": "brand", "align": "center", "padding": 24, "titleSize": 40, "bodySize": 16, "hideOn": []}}]});
        let v = serde_json::json!({
            "doc": doc,
            "page": {"title": title},
            "html": "<div class=\"wb-page\" data-wb-root=\"><h1>Hi</h1></div>",
            "css": ".wb-page{color:red}",
            "fonts": [{"family": "Inter", "weights": [400, 700], "italic": false}],
        });
        v.to_string()
    }

    fn builder_doc_only(sections_json: &str) -> String {
        format!("{{\"doc\":{sections_json}}}")
    }

    // Regression: ntex's default JsonConfig limit (32KB) 413'd every
    // publish/editor-save/builder payload over 32KB after the migration.
    // handler::app now raises it to 2MB; these bodies stay well above the
    // old cap so the default cannot creep back unnoticed.
    #[ntex::test]
    async fn publish_large_content_over_32kb() {
        let mut t = testsupport::T::login("bigpub@t.id").await;
        let content = format!("# Big\n\n{}", "x".repeat(100_000));
        let body = serde_json::json!({
            "content": content, "slug": "big-publish", "format": "markdown"
        })
        .to_string();
        let (s, _, v) = t.post_json("/publish", &body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let len: String = testsupport::q(
            &t.state,
            "SELECT CAST(length(content) AS TEXT) FROM posts WHERE slug='big-publish'",
        )
        .await;
        assert!(len.parse::<i64>().unwrap() > 32_768, "len={len}");
    }

    #[ntex::test]
    async fn editor_update_large_content_over_32kb() {
        let mut t = testsupport::T::login("bigedit@t.id").await;
        let (s, v) = publish_anon(&mut t, "big-edit").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let token = v["edit_token"].as_str().unwrap().to_string();
        let content = format!("# Big edit\n\n{}", "y".repeat(100_000));
        let body = serde_json::json!({"content": content, "format": "markdown"}).to_string();
        let (s, _, v) = t
            .post_json(&format!("/big-edit/edit/{token}"), &body)
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let len: String = testsupport::q(
            &t.state,
            "SELECT CAST(length(content) AS TEXT) FROM posts WHERE slug='big-edit'",
        )
        .await;
        assert!(len.parse::<i64>().unwrap() > 32_768, "len={len}");
    }

    #[ntex::test]
    async fn elementor_publish_large_payload_over_32kb() {
        let mut t = testsupport::T::new(true).await;
        let mut v: serde_json::Value =
            serde_json::from_str(&builder_publish_body("Big Builder")).unwrap();
        v["html"] = serde_json::json!(format!(
            "<div class=\"wb-page\" data-wb-root=\">{}</div>",
            "x".repeat(50_000)
        ));
        let (s, _, v) = t.post_json("/api/elementor/publish", &v.to_string()).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    #[ntex::test]
    async fn elementor_has_provider_flag() {
        // Guest: no provider (locked AI shows the sign-in guide).
        let mut t = testsupport::T::new(true).await;
        let (s, b) = t.get("/elementor").await;
        assert!(
            s == StatusCode::OK && b.contains("data-has-provider=\"\""),
            "{b}"
        );
        // Logged in but no provider yet: still locked (add-provider guide),
        // never a bare "No model / Connected" state.
        let mut t = testsupport::T::login("hasprov@t.id").await;
        let (s, b) = t.get("/elementor").await;
        assert!(
            s == StatusCode::OK && b.contains("data-has-provider=\"\""),
            "{b}"
        );
        // Anthropic-driver providers don't count (builder proxy is
        // OpenAI-driver only); an OpenAI-driver provider unlocks AI.
        let (s, _, _) = t.post_json(
            "/api/ai/providers",
            "{\"name\":\"A\",\"driver\":\"anthropic\",\"base_url\":\"https://api.anthropic.com/v1\",\"api_key\":\"sk-ant-test\",\"models\":[\"claude-sonnet-5\"],\"default_model\":\"claude-sonnet-5\",\"is_default\":true}",
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let (s, b) = t.get("/elementor").await;
        assert!(
            s == StatusCode::OK && b.contains("data-has-provider=\"\""),
            "{b}"
        );
        let (s, _, _) = t.post_json(
            "/api/ai/providers",
            "{\"name\":\"OR\",\"driver\":\"openai\",\"base_url\":\"https://openrouter.ai/api/v1\",\"api_key\":\"sk-or-test\",\"models\":[\"z-ai/glm-5.3:free\"],\"default_model\":\"z-ai/glm-5.3:free\",\"is_default\":true}",
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let (s, b) = t.get("/elementor").await;
        assert!(
            s == StatusCode::OK && b.contains("data-has-provider=\"1\""),
            "{b}"
        );
    }

    #[ntex::test]
    async fn elementor_studio_and_publish_flow() {
        let mut t = testsupport::T::new(true).await;
        // Studio renders without login.
        let (s, b) = t.get("/elementor").await;
        assert!(
            s == StatusCode::OK
                && b.contains("data-mode=\"studio\"")
                && b.contains("/static/builder.js"),
            "{b}"
        );
        // Publish creates a builder post (auto-slug from the page title).
        let (s, _, v) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body("Hello Builder"),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&v).unwrap();
        assert_eq!(v["success"], true);
        let slug = v["slug"].as_str().unwrap().to_string();
        assert!(slug.starts_with("hello-builder"), "{v}");
        assert!(
            v["redirect"]
                .as_str()
                .unwrap()
                .starts_with("/success?slug="),
            "{v}"
        );
        // Public view serves the snapshot full-bleed (no shell chrome).
        let (s, b) = t.get(&format!("/{slug}")).await;
        assert!(s == StatusCode::OK, "{s}");
        assert!(
            b.contains("data-wb-page") && b.contains("Hi</h1>") && b.contains("/static/wb.css"),
            "{b}"
        );
        assert!(!b.contains("id=\"navbar\""), "{b}");
        // Doc + fonts round-trip into the DB.
        let doc: String = testsupport::q(
            &t.state,
            &format!("SELECT builder_doc FROM posts WHERE slug='{slug}'"),
        )
        .await;
        assert!(doc.contains("\"kind\":\"hero\""), "{doc}");
        let fonts: String = testsupport::q(
            &t.state,
            &format!("SELECT builder_fonts FROM posts WHERE slug='{slug}'"),
        )
        .await;
        assert!(fonts.contains("Inter"), "{fonts}");
    }

    #[ntex::test]
    async fn builder_manual_slug_honored() {
        let mut t = testsupport::T::new(true).await;
        // Manual slug wins when provided.
        let (s, _, v) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body_slug("Manual Slug", "cool"),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&v).unwrap()["slug"],
            "cool"
        );
        // Same manual slug collides with a clear 409.
        let (s, _, v) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body_slug("Manual Slug", "cool"),
            )
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
        // Bad manual slug rejected with 400, not silently replaced.
        let (s, _, _) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body_slug("X", "Bad Slug!"),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // Empty slug still auto-generates from the title.
        let (s, _, v) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body("Auto From Title"),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(
            serde_json::from_str::<serde_json::Value>(&v).unwrap()["slug"]
                .as_str()
                .unwrap()
                .starts_with("auto-from-title"),
            "{v}"
        );
    }

    #[ntex::test]
    async fn builder_my_posts_badge() {
        let mut t = testsupport::T::login("bm@t.id").await;
        let (s, _, _) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body("Badge Post"),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = t.get("/my-posts").await;
        assert!(s == StatusCode::OK && b.contains("Builder format"), "{b}");
        assert!(b.contains("/badge-post/builder/"), "{b}");
    }

    #[ntex::test]
    async fn builder_edit_save_publish_guards() {
        // Bad token 404s on all three endpoints.
        let mut t = testsupport::T::new(true).await;
        let (s, _) = t.get("/nope/builder/nope").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = t.post_json("/nope/builder/nope/save", "{}").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = t.post_json("/nope/builder/nope/publish", "{}").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Invalid doc rejected (valid token).
        let mut t = testsupport::T::login("bb@t.id").await;
        let (s, _, _) = t.post_json("/publish", &body("bb-md", "")).await;
        assert_eq!(s, StatusCode::OK);
        let tok: String =
            testsupport::q(&t.state, "SELECT edit_token FROM posts WHERE slug='bb-md'").await;
        // Markdown posts redirect to the code editors.
        let (s, h, _) = t.get_full(&format!("/bb-md/builder/{tok}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get("location").unwrap(), &format!("/bb-md/edit/{tok}"));
        let (s, _, _) = t
            .post_json(&format!("/bb-md/builder/{tok}/save"), "{\"doc\":{}}")
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // Non-builder post rejects builder save/publish.
        let (s, _, _) = t
            .post_json(
                &format!("/bb-md/builder/{tok}/save"),
                &builder_doc_only("{\"sections\": []}"),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[ntex::test]
    async fn builder_edit_round_trip() {
        let mut t = testsupport::T::login("br@t.id").await;
        let (s, _, v) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body("Round Trip"),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&v).unwrap();
        let slug = v["slug"].as_str().unwrap().to_string();
        let edit_url = v["edit_url"].as_str().unwrap().to_string();
        // /edit redirects builder posts into the studio.
        let tok: String = testsupport::q(
            &t.state,
            &format!("SELECT edit_token FROM posts WHERE slug='{slug}'"),
        )
        .await;
        let (s, h, _) = t.get_full(&format!("/{slug}/edit/{tok}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(
            h.get("location").unwrap(),
            &format!("/{slug}/builder/{tok}")
        );
        // Editor boots with the stored doc.
        let (s, b) = t.get(&edit_url).await;
        assert!(
            s == StatusCode::OK && b.contains("data-mode=\"edit\"") && b.contains("hero"),
            "{b}"
        );
        // Draft save refreshes the doc without touching the snapshot.
        let before: String = testsupport::q(
            &t.state,
            &format!("SELECT content FROM posts WHERE slug='{slug}'"),
        )
        .await;
        let (s, _, _) = t
            .post_json(
                &format!("/{slug}/builder/{tok}/save"),
                "{\"doc\":{\"sections\":[1]},\"page\":{\"title\":\"Draft Title\",\"description\":\"Draft desc\",\"indexable\":false}}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let doc: String = testsupport::q(
            &t.state,
            &format!("SELECT builder_doc FROM posts WHERE slug='{slug}'"),
        )
        .await;
        let content: String = testsupport::q(
            &t.state,
            &format!("SELECT content FROM posts WHERE slug='{slug}'"),
        )
        .await;
        assert_eq!(doc, "{\"sections\":[1]}");
        assert_eq!(content, before);
        // Page meta persists on save (title, description, indexable->unlisted).
        let (mtitle, mdesc, mvis): (String, String, String) = (
            testsupport::q(
                &t.state,
                &format!("SELECT title FROM posts WHERE slug='{slug}'"),
            )
            .await,
            testsupport::q(
                &t.state,
                &format!("SELECT description FROM posts WHERE slug='{slug}'"),
            )
            .await,
            testsupport::q(
                &t.state,
                &format!("SELECT visibility FROM posts WHERE slug='{slug}'"),
            )
            .await,
        );
        assert_eq!(
            (mtitle.as_str(), mdesc.as_str(), mvis.as_str()),
            ("Draft Title", "Draft desc", "unlisted")
        );
        // Publish writes snapshot + doc + title.
        let (s, _, v) = t
            .post_json(
                &format!("/{slug}/builder/{tok}/publish"),
                &builder_publish_body("Renamed"),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&v).unwrap();
        assert_eq!(v["redirect"].as_str().unwrap(), &format!("/{slug}"));
        let title: String = testsupport::q(
            &t.state,
            &format!("SELECT title FROM posts WHERE slug='{slug}'"),
        )
        .await;
        assert_eq!(title, "Renamed");
        let (s, b) = t.get(&format!("/{slug}")).await;
        assert!(s == StatusCode::OK && b.contains("Hi</h1>"), "{b}");
    }

    #[ntex::test]
    async fn builder_editor_boots_indexable() {
        let mut t = testsupport::T::login("bi@t.id").await;
        let (s, _, v) = t
            .post_json("/api/elementor/publish", &builder_publish_body("Idx Flag"))
            .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&v).unwrap();
        let slug = v["slug"].as_str().unwrap().to_string();
        let tok: String = testsupport::q(
            &t.state,
            &format!("SELECT edit_token FROM posts WHERE slug='{slug}'"),
        )
        .await;
        // Public post boots with the toggle on.
        let (s, b) = t.get(&format!("/{slug}/builder/{tok}")).await;
        assert!(s == StatusCode::OK && b.contains("indexable"), "{b}");
        // Flip to unlisted via save; reboot must carry the flag so the next
        // autosave does not flip it back to public.
        let (s, _, _) = t
            .post_json(
                &format!("/{slug}/builder/{tok}/save"),
                "{\"doc\":{\"sections\":[]},\"page\":{\"title\":\"Idx Flag\",\"indexable\":false}}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let vis: String = testsupport::q(
            &t.state,
            &format!("SELECT visibility FROM posts WHERE slug='{slug}'"),
        )
        .await;
        assert_eq!(vis, "unlisted");
        let (s, b) = t.get(&format!("/{slug}/builder/{tok}")).await;
        assert!(s == StatusCode::OK && b.contains("indexable"), "{b}");
    }

    #[ntex::test]
    async fn builder_save_renames_slug_immediately() {
        let mut t = testsupport::T::login("bsr@t.id").await;
        let (s, _, v) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body("Rename Save"),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&v).unwrap();
        let slug = v["slug"].as_str().unwrap().to_string();
        let tok: String = testsupport::q(
            &t.state,
            &format!("SELECT edit_token FROM posts WHERE slug='{slug}'"),
        )
        .await;
        // Rename via Page settings save: 200 + canonical slug echoed back.
        let (s, _, v) = t
            .post_json(
                &format!("/{slug}/builder/{tok}/save"),
                "{\"doc\":{\"sections\":[]},\"page\":{\"title\":\"Rename Save\",\"slug\":\"renamed-via-save\"}}",
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&v).unwrap()["slug"],
            "renamed-via-save"
        );
        let row: String = testsupport::q(
            &t.state,
            "SELECT slug FROM posts WHERE slug='renamed-via-save'",
        )
        .await;
        assert_eq!(row, "renamed-via-save");
        // Old editor URL is gone; the new one serves the renamed post.
        let (s, _) = t.get(&format!("/{slug}/builder/{tok}")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, b) = t.get(&format!("/renamed-via-save/builder/{tok}")).await;
        assert!(s == StatusCode::OK && b.contains("renamed-via-save"), "{s}");
        // Collision + invalid renames rejected, stored slug untouched.
        let (s, _, _) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body_slug("Other", "taken-xyz"),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, v) = t
            .post_json(
                &format!("/renamed-via-save/builder/{tok}/save"),
                "{\"doc\":{\"sections\":[]},\"page\":{\"slug\":\"taken-xyz\"}}",
            )
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
        let (s, _, v) = t
            .post_json(
                &format!("/renamed-via-save/builder/{tok}/save"),
                "{\"doc\":{\"sections\":[]},\"page\":{\"slug\":\"Bad Slug!\"}}",
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        let row: String = testsupport::q(
            &t.state,
            "SELECT slug FROM posts WHERE slug='renamed-via-save'",
        )
        .await;
        assert_eq!(row, "renamed-via-save");
    }

    #[ntex::test]
    async fn builder_publish_rename_and_meta() {
        let mut t = testsupport::T::login("brn@t.id").await;
        let (s, _, v) = t
            .post_json("/api/elementor/publish", &builder_publish_body("Rename Me"))
            .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&v).unwrap();
        let slug = v["slug"].as_str().unwrap().to_string();
        let tok: String = testsupport::q(
            &t.state,
            &format!("SELECT edit_token FROM posts WHERE slug='{slug}'"),
        )
        .await;
        // Rename + description via Page settings at publish.
        let mut body: serde_json::Value =
            serde_json::from_str(&builder_publish_body("Renamed")).unwrap();
        body["page"] = serde_json::json!({"title": "Renamed", "slug": "renamed-ok", "description": "New desc", "indexable": true});
        let (s, _, v) = t
            .post_json(&format!("/{slug}/builder/{tok}/publish"), &body.to_string())
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&v).unwrap()["slug"],
            "renamed-ok"
        );
        let row: String = testsupport::q(&t.state, "SELECT slug || '|' || title || '|' || description || '|' || visibility FROM posts WHERE id=(SELECT id FROM posts WHERE slug='renamed-ok')").await;
        assert_eq!(row, "renamed-ok|Renamed|New desc|public");
        // Old address is gone; new one serves.
        let (s, _) = t.get(&format!("/{slug}")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, b) = t.get("/renamed-ok").await;
        assert!(s == StatusCode::OK && b.contains("data-wb-page"), "{s}");
        // Collision renames abort with a clear 409.
        let (s, _, _) = t
            .post_json(
                "/api/elementor/publish",
                &builder_publish_body_slug("Other", "taken-slug"),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let mut clash: serde_json::Value =
            serde_json::from_str(&builder_publish_body("X")).unwrap();
        clash["page"] = serde_json::json!({"title": "X", "slug": "taken-slug"});
        let (s, _, v) = t
            .post_json(
                "/renamed-ok/builder/{tok}/publish"
                    .replace("{tok}", &tok)
                    .as_str(),
                &clash.to_string(),
            )
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
    }

    #[ntex::test]
    async fn builder_fonts_link_shapes() {
        assert_eq!(super::builder_fonts_link(""), "");
        assert_eq!(super::builder_fonts_link("[]"), "");
        assert_eq!(super::builder_fonts_link("nope"), "");
        let got = super::builder_fonts_link(
            "[{\"family\":\"Space Grotesk\",\"weights\":[500,700],\"italic\":false}]",
        );
        assert_eq!(
            got, "https://fonts.googleapis.com/css2?family=Space+Grotesk:wght@500;700&display=swap",
            "{got}"
        );
        let got =
            super::builder_fonts_link("[{\"family\":\"Inter\",\"weights\":[],\"italic\":true}]");
        assert!(got.contains("family=Inter:ital,wght@0,400;1,400"), "{got}");
    }

    #[ntex::test]
    async fn move_domain_guards() {
        let mut t = testsupport::T::login("mv@t.id").await;
        let (pid, token) = publish_owned(&mut t, "mv-post").await;
        let _ = token;
        let pool = t.state.pool.clone();
        db::write(&pool, |c| db::domains::create(c, "mv.example.com", 1))
            .await
            .unwrap();
        // Anon cannot move.
        let mut anon = testsupport::T::anon(&t.state).await;
        let (s, _, _) = anon
            .put_json(
                &format!("/api/posts/{pid}/domain"),
                "{\"domain\":\"mv.example.com\"}",
            )
            .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // Move works for owner+owned domain.
        let (s, _, b) = t
            .put_json(
                &format!("/api/posts/{pid}/domain"),
                "{\"domain\":\"mv.example.com\"}",
            )
            .await;
        assert!(s == StatusCode::OK && b.contains("true"), "{b}");
        let (s, _) = t.get("/mv-post").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Unknown destination 404s.
        let (s, _, _) = t
            .put_json(
                &format!("/api/posts/{pid}/domain"),
                "{\"domain\":\"nope.example\"}",
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Settings page offers the domain radio for the owner.
        let tok: String = testsupport::q(
            &t.state,
            "SELECT edit_token FROM posts WHERE slug='mv-post'",
        )
        .await;
        let (s, b) = t.get(&format!("/mv-post/settings/{tok}")).await;
        assert!(s == StatusCode::OK && b.contains("mv.example.com"), "{b}");
    }
}
