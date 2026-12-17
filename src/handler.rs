pub mod admin;
pub mod ai;
pub mod api;
pub mod auth;
pub mod blog;
pub mod device;
pub mod domains;
pub mod errors;
pub mod media;
pub mod pages;
pub mod posts;
pub mod seo;
pub mod setting;
#[cfg(test)]
pub mod testsupport;

use std::convert::Infallible;
use std::sync::Arc;

use axum::{
    Router,
    extract::{FromRequestParts, Path, Request, State},
    http::{StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
    routing::post,
};

use crate::{config::Config, db, mail, middleware as mw, templates};

#[derive(Clone)]
pub struct AppState {
    pub pool: db::Pool,
    pub cfg: Arc<Config>,
    pub mail: Arc<dyn mail::Sender>,
    pub static_dir: String,
    /// Hand-placed images served as-is via /public (og-image, thumbnails).
    pub public_dir: String,
    /// Markdown blog posts (blog/*.md) rendered at /blog.
    pub blog_dir: String,
    /// Two-tier publish limiter (5/hr anon per IP, 50/hr auth per user).
    pub publish_limit: mw::publish_limit::PublishLimit,
    /// Per-user media upload limiter (login-only writes; see media.rs).
    pub upload_limit: mw::upload_limit::UploadLimit,
    /// Single-flight gate for image decode/re-encode (CPU/memory bound).
    pub decode_semaphore: Arc<tokio::sync::Semaphore>,
    /// Boot time for /healthz uptime. Zero-ish in tests (Instant::now at setup).
    pub started_at: std::time::Instant,
}

#[cfg(test)]
impl AppState {
    /// Test app: temp DB + log mail. `verify`: REQUIRE_EMAIL_VERIFICATION.
    pub fn test_with(verify: bool) -> (Self, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("app.db");
        let pool = db::open(db_path.to_str().unwrap());
        db::migrate(&pool);
        let mut cfg = Config::load();
        cfg.env = "dev".into();
        cfg.email_driver = "log".into();
        cfg.require_email_verification = verify;
        let mail: Arc<dyn mail::Sender> = new_log_sender();
        let tmp_static = dir.path().join("static");
        std::fs::create_dir_all(&tmp_static).unwrap();
        for f in ["app.js", "theme.js", "post.js", "landing.js", "publish.js", "success.js", "password.js"] {
            std::fs::write(tmp_static.join(f), "x").unwrap();
        }
        std::fs::write(tmp_static.join("favicon.svg"), "<svg/>").unwrap();
        let tmp_public = dir.path().join("public");
        std::fs::create_dir_all(&tmp_public).unwrap();
        std::fs::write(tmp_public.join("slugpost-icon-new-48.png"), "x").unwrap();
        let tmp_blog = dir.path().join("blog");
        std::fs::create_dir_all(&tmp_blog).unwrap();
        std::fs::write(
            tmp_blog.join("sample-post.md"),
            "---\ntitle: Sample Post\ndate: 2026-12-17\ndescription: A sample post.\n---\n# Hello Blog\n\nSample body.\n",
        )
        .unwrap();
        (
            Self {
                pool,
                cfg: Arc::new(cfg),
                mail,
                static_dir: tmp_static.to_str().unwrap().to_string(),
                public_dir: tmp_public.to_str().unwrap().to_string(),
                blog_dir: tmp_blog.to_str().unwrap().to_string(),
                publish_limit: mw::publish_limit::PublishLimit::new(),
                upload_limit: mw::upload_limit::UploadLimit::new(),
                decode_semaphore: Arc::new(tokio::sync::Semaphore::new(1)),
                started_at: std::time::Instant::now(),
            },
            dir,
        )
    }
}

#[cfg(test)]
fn new_log_sender() -> Arc<dyn mail::Sender> {
    struct L;
    impl mail::Sender for L {
        fn send(&self, _to: &str, _s: &str, _h: &str, _t: &str) -> Result<(), String> {
            Ok(())
        }
    }
    Arc::new(L)
}

/// Ctx: per-request summary for handlers (no body — safe to combine with Form).
/// User/CSRF/flash come from middleware; headers are for cookies + TLS detection.
/// `domain` is the verified custom-domain host when the gate scoped the request.
pub struct Ctx {
    pub user: Option<mw::session::User>,
    pub csrf: String,
    pub flash: Option<mw::flash::Flash>,
    pub headers: axum::http::HeaderMap,
    pub domain: Option<mw::domain::CustomDomain>,
}

impl Ctx {
    pub fn from_request(req: &Request) -> Self {
        Self {
            user: mw::session::current(req),
            csrf: mw::csrf::current(req),
            flash: mw::flash::current(req),
            headers: req.headers().clone(),
            domain: req.extensions().get::<mw::domain::CustomDomain>().cloned(),
        }
    }

    /// Active slug namespace: verified custom-domain host or "" (main app).
    pub fn namespace(&self) -> String {
        self.domain.as_ref().map(|d| d.host.clone()).unwrap_or_default()
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Ctx {
    type Rejection = Infallible;
    async fn from_request_parts(parts: &mut Parts, _s: &S) -> Result<Self, Self::Rejection> {
        Ok(Ctx {
            user: parts.extensions.get::<mw::session::User>().cloned(),
            csrf: parts
                .extensions
                .get::<mw::csrf::CsrfToken>()
                .map(|t| t.0.clone())
                .unwrap_or_default(),
            flash: parts.extensions.get::<mw::flash::Flash>().cloned(),
            headers: parts.headers.clone(),
            domain: parts.extensions.get::<mw::domain::CustomDomain>().cloned(),
        })
    }
}

/// Single router (mirrors slugpost-v2 routes/web.go): used by main + tests.
/// Two groups: `machine` (health/static/well-known — no HTML, no forms,
/// no session, minimal security headers) and `html` (everything else,
/// full stack: flash + session + CSRF + full CSP).
pub fn router(state: AppState) -> Router {
    let enforce_csrf = state.cfg.env == "prod";
    let rl = mw::ratelimit::RateLimit::new(20).with_trust_proxy(state.cfg.trust_proxy);
    let view_rl = mw::ratelimit::RateLimit::new(60).with_trust_proxy(state.cfg.trust_proxy);
    let device_rl = mw::ratelimit::RateLimit::new(30).with_trust_proxy(state.cfg.trust_proxy);
    let machine = Router::new()
        .route("/healthz", get(healthz))
        .merge(api::v1_routes())
        .merge(api::moderation_routes())
        .merge(device::machine_routes().route_layer(middleware::from_fn_with_state(device_rl, rate_limit)))
        .route("/api/views/{slug}", post(posts::record_view).route_layer(middleware::from_fn_with_state(view_rl, rate_limit)))
        .route(
            "/public/{*path}",
            get(serve_public).route_layer(middleware::from_fn(mw::security::cache_public)),
        )
        .route(
            "/static/{*path}",
            get(serve_static).route_layer(middleware::from_fn(mw::security::cache_static)),
        )
        .route("/.well-known/security.txt", get(errors::security_txt))
        .route("/favicon.ico", get(favicon))
        .layer(middleware::from_fn(mw::security::security_minimal));
    let admin_router = Router::new()
        .route("/admin", get(admin::page))
        .route("/admin/review", get(admin::review))
        .route("/admin/review/{id}/approve", post(admin::approve))
        .route("/admin/review/{id}/delete", post(admin::purge))
        .route_layer(middleware::from_fn(require_auth))
        .route_layer(middleware::from_fn(require_role));
    let html = Router::new()
        .route("/", get(home))
        .merge(auth::routes().route_layer(middleware::from_fn_with_state(
            rl,
            rate_limit,
        )))
        .merge(admin_router)
        .merge(errors::routes())
        .merge(pages::routes())
        .merge(blog::routes())
        .merge(domains::routes())
        .merge(media::routes())
        .merge(seo::routes())
        .merge(setting::routes())
        .merge(device::routes().route_layer(middleware::from_fn(require_auth)))
        .merge(ai::routes())
        .merge(posts::routes())
        .layer(middleware::from_fn(mw::flash::load_flash))
        .layer(middleware::from_fn_with_state(state.pool.clone(), mw::session::load_user))
        .layer(middleware::from_fn_with_state(enforce_csrf, mw::csrf::csrf))
        .layer(middleware::from_fn(mw::security::security));
    // Custom-domain gate runs outermost (single top-level layer, so it
    // executes before every inner route_layer): main-app hosts pass
    // through, verified domains get scoped + homepage rewrite, unknown
    // hosts 404.
    let gate_state = state.clone();
    Router::new()
        .merge(machine)
        .merge(html)
        .layer(middleware::from_fn_with_state(gate_state, mw::domain::gate))
        .with_state(state)
}

async fn rate_limit(
    State(rl): State<mw::ratelimit::RateLimit>,
    req: Request,
    next: Next,
) -> Response {
    rl.layer(req, next).await
}

fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "css" => "text/css",
        "js" => "application/javascript",
        "mjs" => "text/javascript; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "json" => "application/json",
        "md" => "text/markdown; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn serve_static(State(s): State<AppState>, Path(path): Path<String>) -> impl IntoResponse {
    serve_file(&s.static_dir, path).await
}

async fn serve_public(State(s): State<AppState>, Path(path): Path<String>) -> impl IntoResponse {
    serve_file(&s.public_dir, path).await
}

async fn serve_file(dir: &str, path: String) -> impl IntoResponse {
    // Block path traversal (CWE-22): axum percent-decodes before matching,
    // so `%2e%2e` arrives here as `..`. Reject any `..` segment plus
    // absolute and Windows-style paths before touching the filesystem.
    // Legit asset names are bare filenames, so this never false-positives.
    let traversal = path.starts_with('/') || path.contains('\\') || path.split('/').any(|seg| seg == "..");
    if traversal {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    let name = crate::assets::file(&path);
    let full = format!("{}/{}", dir.trim_end_matches('/'), name);
    match tokio::fs::read(&full).await {
        Ok(b) => ([(header::CONTENT_TYPE, mime_for(&full))], b).into_response(),
        // Explicit no-store: the cache_* route layers key off the URL hash
        // alone, so without this a hashed-looking miss would be served
        // `immutable` — permanently poisoning edge caches with a 404.
        Err(_) => (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")], "not found").into_response(),
    }
}

pub(crate) async fn require_auth(req: Request, next: middleware::Next) -> impl IntoResponse {
    if req.extensions().get::<mw::session::User>().is_some() {
        next.run(req).await
    } else {
        (StatusCode::SEE_OTHER, [(axum::http::header::LOCATION, "/login")], String::new()).into_response()
    }
}

/// Mirrors Go `middleware.RequireRole("admin")`: anon -> login, non-admin -> 403.
async fn require_role(req: Request, next: middleware::Next) -> impl IntoResponse {
    match req.extensions().get::<mw::session::User>() {
        None => (StatusCode::SEE_OTHER, [(axum::http::header::LOCATION, "/login")], String::new()).into_response(),
        Some(u) if !u.is_admin() => (StatusCode::FORBIDDEN, "forbidden").into_response(),
        _ => next.run(req).await.into_response(),
    }
}

// Browsers request /favicon.ico unprompted on every fresh visit. Serve the
// hashed favicon (immutable, like Go) instead of a full-stack 404 page.
// Fixed filename — no user input, so no traversal check needed.
async fn favicon(State(s): State<AppState>) -> impl IntoResponse {
    let full = format!("{}/{}", s.static_dir.trim_end_matches('/'), crate::assets::file("favicon.svg"));
    match tokio::fs::read(&full).await {
        Ok(b) => (
            [
                (header::CONTENT_TYPE, "image/svg+xml"),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            b,
        )
            .into_response(),
        // Same poison-404 guard as serve_static (hashed URL, missing file).
        Err(_) => (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")], "not found").into_response(),
    }
}

async fn home(State(s): State<AppState>, ctx: Ctx) -> impl IntoResponse {
    let Some(dom) = ctx.domain.clone() else {
        // Main app: the landing page. Fully static (no user, no form), so
        // browsers and Cloudflare may cache it — custom-domain `/` below
        // stays dynamic and keeps the stack's `private, no-store`.
        return (
            [(header::CACHE_CONTROL, "public, max-age=3600, s-maxage=3600")],
            Html(templates::s(templates::LandingT)),
        )
            .into_response();
    };
    // Custom domain: homepage post when one is selected, else the
    // domain's public post index (never the main-app landing page).
    let pool = s.pool.clone();
    let host = dom.host.clone();
    let row = db::blocking(&pool, move |c| db::domains::by_host(c, &host))
        .await
        .unwrap_or(None);
    let Some(d) = row else {
        // The gate 404s unknown hosts before we get here; belt-and-braces.
        return (StatusCode::NOT_FOUND, "Unknown domain").into_response();
    };
    if !d.homepage_slug.is_empty() {
        return posts::render_post(&s, &ctx, d.homepage_slug).await;
    }
    let pool = s.pool.clone();
    let host = d.host.clone();
    let items = db::blocking(&pool, move |c| {
        Ok::<_, rusqlite::Error>(
            db::posts::list_by_domain(c, &host)?
                .into_iter()
                .filter(|p| p.is_visible(posts::now_secs()) && p.visibility == "public")
                .map(|p| {
                    let mut desc = p.description.clone();
                    if desc.trim().is_empty() {
                        desc = crate::markdown::preview(&p.content, 160);
                    }
                    let title = if p.title.trim().is_empty() { "Untitled".to_string() } else { p.title.clone() };
                    templates::DomainIndexItem {
                        slug: p.slug,
                        title_or_untitled: title.clone(),
                        title,
                        description: desc,
                        created_fmt: templates::fmt_date(&p.created_at),
                        view_count: p.view_count,
                    }
                })
                .collect::<Vec<_>>(),
        )
    })
    .await
    .unwrap_or_default();
    let total = items.len();
    let body = templates::s(templates::DomainIndexT {
        host: d.host,
        has_posts: !items.is_empty(),
        total_posts: total,
        items,
    });
    Html(templates::slug_page(&ctx.csrf, posts::slug_user(&ctx), "", body)).into_response()
}

async fn healthz(axum::extract::State(s): axum::extract::State<AppState>, req: Request) -> impl IntoResponse {
    if db::ping(&s.pool).await.is_err() {
        if wants_json(req.uri().query(), req.headers()) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CONTENT_TYPE, "application/json")],
                "{\"status\":\"unhealthy\",\"error\":\"db ping failed\"}".to_string(),
            )
                .into_response();
        }
        return (StatusCode::SERVICE_UNAVAILABLE, "unhealthy").into_response();
    }
    if wants_json(req.uri().query(), req.headers()) {
        let mut body = format!("{{\"status\":\"ok\",\"env\":{:?},\"uptime\":{:?}", s.cfg.env, uptime(&s));
        let pool = s.pool.clone();
        if let Ok(n) = db::blocking(&pool, |c| db::jobs::count(c)).await {
            body.push_str(&format!(",\"queue_depth\":{n}"));
        }
        body.push('}');
        return ([(header::CONTENT_TYPE, "application/json")], body).into_response();
    }
    (StatusCode::OK, "ok").into_response()
}

/// JSON when `?format=json` or `Accept: application/json` (mirrors Go wantsJSON).
pub(crate) fn wants_json(query: Option<&str>, headers: &axum::http::HeaderMap) -> bool {
    if query.is_some_and(|q| {
        q.split('&').any(|p| {
            let mut kv = p.splitn(2, '=');
            kv.next() == Some("format") && kv.next() == Some("json")
        })
    }) {
        return true;
    }
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|part| part.trim().split(';').next().unwrap_or("").trim() == "application/json")
}

/// Truncated-second uptime like Go (`1m2s`, never sub-second noise).
fn uptime(s: &AppState) -> String {
    fmt_uptime(s.started_at.elapsed().as_secs())
}

fn fmt_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{}h{}m{}s", secs / 3600, (secs % 3600) / 60, secs % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::testsupport;
    use axum::http::StatusCode;

    #[tokio::test]
    async fn home_is_landing() {
        let mut t = testsupport::T::new(true);
        let (s, b) = t.get("/").await;
        assert!(s == StatusCode::OK && b.contains("Publish") && b.contains("markdown"), "{b}");
        assert!(b.contains("/publish") && b.contains("SlugPost"), "{b}");
        // No-JS fallback: direct links work standalone.
        let mut t = testsupport::T::login("home@t.id").await;
        let (s, b) = t.get("/").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("/publish"), "{b}");
    }

    #[tokio::test]
    async fn healthz_ok() {
        let mut t = testsupport::T::new(true);
        let (s, b) = t.get("/healthz").await;
        assert!(s == StatusCode::OK && b == "ok", "{b}");
    }

    #[tokio::test]
    async fn health_json_has_queue_depth() {
        let mut t = testsupport::T::new(true);
        // ?format=json
        let (s, h, b) = t.get_full("/healthz?format=json").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h.get("content-type").unwrap(), "application/json");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["status"], "ok");
        assert!(v.get("queue_depth").is_some(), "health must include queue_depth, got {b}");
        // Accept: application/json (raw request with header)
        use axum::http::{HeaderValue, Request, header};
        use tower::ServiceExt;
        let req = Request::builder()
            .uri("/healthz")
            .header(header::ACCEPT, HeaderValue::from_static("application/json; charset=utf-8"))
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = t.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(v.get("queue_depth").is_some(), "accept json must include queue_depth");
    }

    #[tokio::test]
    async fn theme_toggle_present() {
        // Slug shell pages carry the dark toggle + pre-paint script.
        let mut t = testsupport::T::new(true);
        let (s, b) = t.get("/publish").await;
        assert_eq!(s, StatusCode::OK);
        for want in ["theme.js", "id=\"theme-toggle\"", "aria-label=\"Toggle dark mode\""] {
            assert!(b.contains(want), "publish must contain {want}");
        }
    }

    #[tokio::test]
    async fn forms_use_novalidate() {
        // Native browser bubbles would shadow our designed server-side
        // per-field errors — forms must opt out (novalidate).
        let mut t = testsupport::T::new(true);
        // login/register are Google-only standalone pages (no forms).
        for uri in ["/forgot", "/reset?token=x", "/verify-resend"] {
            let (s, b) = t.get(uri).await;
            assert!(s == StatusCode::OK && b.contains("novalidate"), "{uri}: {b}");
        }
    }

    #[tokio::test]
    async fn static_hit_and_miss() {
        let mut t = testsupport::T::new(true);
        let (s, b) = t.get("/static/app.js").await;
        assert!(s == StatusCode::OK && b == "x", "{b}");
        let (s, b) = t.get("/static/does-not-exist.css").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(b.contains("not found"), "{b}");
        // Misses are never cacheable — even hashed-looking ones, or the
        // edge would store the 404 for a year (poison-404 regression).
        let (_, h, _) = t.get_full("/static/does-not-exist.abc12345.css").await;
        assert_eq!(h.get("cache-control").unwrap(), "no-store");
    }

    #[tokio::test]
    async fn static_traversal_blocked() {
        // CWE-22: encoded `..` must not escape the static dir (regression:
        // /static/%2e%2e/Cargo.toml once returned 200 with file contents).
        // canary.txt lives ONLY in the parent of the static dir.
        let mut t = testsupport::T::new(true);
        let parent = std::path::Path::new(&t.state.static_dir).parent().unwrap().to_path_buf();
        std::fs::write(parent.join("canary.txt"), "CANARY").unwrap();
        for uri in [
            "/static/%2e%2e/canary.txt",
            "/static/%2E%2E/canary.txt",
            "/static/%2e%2e/%2e%2e/canary.txt",
            "/static/..%2fcanary.txt",
        ] {
            let (s, b) = t.get(uri).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{uri}");
            assert!(!b.contains("CANARY"), "{uri} escaped the static dir: {b}");
        }
        // Legit files still serve.
        let (s, b) = t.get("/static/app.js").await;
        assert!(s == StatusCode::OK && b == "x", "{b}");
    }

    #[tokio::test]
    async fn cache_contract_machine_vs_html() {
        let mut t = testsupport::T::new(true);
        // Static HTML entry points: shared-cacheable (no user, no form) so
        // Cloudflare can serve HITs; the s-maxage is the edge signal.
        let (s, h, _) = t.get_full("/").await;
        assert_eq!(s, StatusCode::OK);
        assert!(h.get("content-security-policy").is_some(), "HTML must carry CSP");
        assert_eq!(h.get("cache-control").unwrap(), "public, max-age=3600, s-maxage=3600");
        // Dynamic HTML pages: full CSP + private, no-store (personalized + CSRF forms).
        let (_, h, _) = t.get_full("/login").await;
        assert_eq!(h.get("cache-control").unwrap(), "private, no-store");
        // Machine endpoints: minimal headers, no cookies, no CSP.
        for uri in ["/healthz", "/.well-known/security.txt", "/static/app.js", "/public/slugpost-icon-new-48.png", "/favicon.ico"] {
            let (s, h, _) = t.get_full(uri).await;
            assert_eq!(s, StatusCode::OK, "{uri}");
            assert!(h.get("content-security-policy").is_none(), "{uri} must not carry CSP");
            assert!(h.get("set-cookie").is_none(), "{uri} must not set cookies");
        }
        // Truly static bytes may be shared-cached; health checks must not.
        let (_, h, _) = t.get_full("/.well-known/security.txt").await;
        assert_eq!(h.get("cache-control").unwrap(), "public, max-age=3600");
        let (_, h, _) = t.get_full("/healthz").await;
        assert!(h.get("cache-control").is_none(), "healthz must not declare cacheability");
        // /public/* brand assets: bounded 1-day shared cache (no content
        // hash in the filename, so never immutable).
        let (_, h, _) = t.get_full("/public/slugpost-icon-new-48.png").await;
        assert_eq!(h.get("cache-control").unwrap(), "public, max-age=86400");
        // Favicon: hashed bytes served immutable (mirrors Go's /favicon.ico).
        let (s, h, b) = t.get_full("/favicon.ico").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("<svg"), "favicon body");
        assert_eq!(h.get("cache-control").unwrap(), "public, max-age=31536000, immutable");
    }

    #[test]
    fn mime_for_all() {
        assert_eq!(super::mime_for("a.css"), "text/css");
        assert_eq!(super::mime_for("a.mjs"), "text/javascript; charset=utf-8");
        assert_eq!(super::mime_for("a.js"), "application/javascript");
        assert_eq!(super::mime_for("a.svg"), "image/svg+xml");
        assert_eq!(super::mime_for("a.png"), "image/png");
        assert_eq!(super::mime_for("a.jpg"), "image/jpeg");
        assert_eq!(super::mime_for("a.jpeg"), "image/jpeg");
        assert_eq!(super::mime_for("a.ico"), "image/x-icon");
        assert_eq!(super::mime_for("a.woff2"), "font/woff2");
        assert_eq!(super::mime_for("a.woff"), "font/woff");
        assert_eq!(super::mime_for("a.bin"), "application/octet-stream");
        assert_eq!(super::mime_for("index.json"), "application/json");
        assert_eq!(super::mime_for("SKILL.md"), "text/markdown; charset=utf-8");
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::{fmt_uptime, testsupport, wants_json};
    use axum::http::{HeaderMap, StatusCode};

    #[test]
    fn fmt_uptime_boundaries() {
        assert_eq!(fmt_uptime(0), "0s");
        assert_eq!(fmt_uptime(59), "59s");
        assert_eq!(fmt_uptime(61), "1m1s");
        assert_eq!(fmt_uptime(3599), "59m59s");
        assert_eq!(fmt_uptime(3600), "1h0m0s");
        assert_eq!(fmt_uptime(3661), "1h1m1s");
    }

    #[test]
    fn wants_json_matrix() {
        assert!(wants_json(Some("format=json"), &HeaderMap::new()));
        let mut h = HeaderMap::new();
        h.insert(axum::http::header::ACCEPT, "application/json".parse().unwrap());
        assert!(wants_json(None, &h));
        assert!(!wants_json(None, &HeaderMap::new()));
        let mut h2 = HeaderMap::new();
        h2.insert(axum::http::header::ACCEPT, "text/html".parse().unwrap());
        assert!(!wants_json(None, &h2));
    }

    #[tokio::test]
    async fn healthz_broken_db_is_503() {
        let t0 = testsupport::T::new(true);
        let mut state = t0.state.clone();
        // min_idle(0): stay lazy so build succeeds; the first checkout fails instead.
        // connection_timeout tiny: r2d2 defaults to 30s of retrying a dead DB.
        state.pool = crate::db::broken_for_test("/proc/definitely-not-here-12345/x.db");
        let mut t = testsupport::T::anon(&state);
        let (s, b) = t.get("/healthz").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(b, "unhealthy");
        let (s, _, b) = t.get_full("/healthz?format=json").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert!(b.contains("db ping failed"), "{b}");
    }

    #[tokio::test]
    async fn health_json_without_jobs_table_has_no_queue_depth() {
        let t0 = testsupport::T::new(true);
        let pool = t0.state.pool.clone();
        crate::db::write(&pool, |c| c.execute_batch("DROP TABLE jobs")).await.unwrap();
        let mut t = testsupport::T::anon(&t0.state);
        let (s, b) = t.get_json("/healthz").await;
        assert_eq!(s, StatusCode::OK);
        assert!(!b.contains("queue_depth"), "{b}");
    }

    #[tokio::test]
    async fn healthz_started_at_uptime() {
        let t0 = testsupport::T::new(true);
        let mut state = t0.state.clone();
        state.started_at = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(90))
            .unwrap_or_else(std::time::Instant::now);
        let mut t = testsupport::T::anon(&state);
        let (s, h, b) = t.get_full("/healthz?format=json").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h.get("content-type").unwrap(), "application/json");
        assert!(b.contains("1m30s"), "{b}");
    }

    #[tokio::test]
    async fn favicon_missing_is_404() {
        let t0 = testsupport::T::new(true);
        let mut state = t0.state.clone();
        let empty = tempfile::tempdir().unwrap();
        state.static_dir = empty.path().to_str().unwrap().to_string();
        let mut t = testsupport::T::anon(&state);
        let (s, _) = t.get("/favicon.ico").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }



}
