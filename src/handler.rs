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

use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use ntex::http::{header, StatusCode};
use ntex::service::fn_service_st;
use ntex::web::{
    self, middleware::from_fn, App, DefaultError, HttpRequest, HttpResponse, WebError, WebRequest,
};

use crate::{config::Config, db, mail, middleware as mw, templates};

// ---------------------------------------------------------------------------
// State: Shared (process-wide, Arc) + WorkerState (per ntex worker thread,
// holding that worker's read connection). Deref makes `st.cfg`, `st.pool`
// etc. read exactly like the old axum AppState.
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Shared {
    pub pool: db::Pool,
    pub cfg: Arc<Config>,
    pub mail: Arc<dyn mail::Sender>,
    pub static_dir: String,
    pub public_dir: String,
    pub blog_dir: String,
    pub publish_limit: mw::publish_limit::PublishLimit,
    pub upload_limit: mw::upload_limit::UploadLimit,
    /// Route rate limiters (auth 20/min, views 60/min, device 30/min).
    pub auth_rl: mw::ratelimit::RateLimit,
    pub view_rl: mw::ratelimit::RateLimit,
    pub device_rl: mw::ratelimit::RateLimit,
    /// Single-flight gate for image decode/re-encode (CPU/memory bound).
    pub decode_semaphore: Arc<tokio::sync::Semaphore>,
    /// Boot time for /healthz uptime. Zero-ish in tests (Instant::now at setup).
    pub started_at: std::time::Instant,
}

impl Shared {
    pub fn rate_limiters(
        trust_proxy: bool,
    ) -> (
        mw::ratelimit::RateLimit,
        mw::ratelimit::RateLimit,
        mw::ratelimit::RateLimit,
    ) {
        (
            mw::ratelimit::RateLimit::new(20).with_trust_proxy(trust_proxy),
            mw::ratelimit::RateLimit::new(60).with_trust_proxy(trust_proxy),
            mw::ratelimit::RateLimit::new(30).with_trust_proxy(trust_proxy),
        )
    }
}

/// Per-worker state handed to every handler/filter/middleware service.
/// `read` is this worker's own SQLite read connection (`query_only`);
/// `Rc` is sound because ntex state never leaves its worker thread.
#[derive(Clone)]
pub struct WorkerState {
    pub shared: Arc<Shared>,
    read: Option<Rc<rusqlite::Connection>>,
}

impl Deref for WorkerState {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        &self.shared
    }
}

impl web::State for WorkerState {
    type Error = DefaultError;
}

impl WorkerState {
    pub fn new(shared: Arc<Shared>) -> Self {
        let read = shared.pool.read_conn().ok().map(Rc::new);
        Self { shared, read }
    }

    /// This worker's read connection, when the DB is reachable.
    pub fn read_conn(&self) -> Option<&rusqlite::Connection> {
        self.read.as_deref()
    }

    /// Inline read on this worker's connection (slow-query logged).
    /// Replaces the old `db::blocking(pool, ..).await` spawn_blocking hop.
    pub fn read<T, E>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T, E>,
    ) -> Result<T, String>
    where
        E: std::fmt::Display,
    {
        match &self.read {
            Some(conn) => db::query(conn, f),
            None => Err("db unavailable".to_string()),
        }
    }
}

#[cfg(test)]
impl Shared {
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
        for f in [
            "app.js",
            "theme.js",
            "post.js",
            "landing.js",
            "publish.js",
            "success.js",
            "password.js",
        ] {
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
        let (auth_rl, view_rl, device_rl) = Self::rate_limiters(cfg.trust_proxy);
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
                auth_rl,
                view_rl,
                device_rl,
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

/// Ctx: per-request summary for handlers (no body — safe to combine with
/// Form). User/CSRF/flash come from filters (request extensions);
/// headers are for cookies + TLS detection. `domain` is the verified
/// custom-domain host when the gate scoped the request.
pub struct Ctx {
    pub user: Option<mw::session::User>,
    pub csrf: String,
    pub flash: Option<mw::flash::Flash>,
    pub headers: ntex::http::HeaderMap,
    pub domain: Option<mw::domain::CustomDomain>,
}

impl Ctx {
    pub fn from_request(req: &HttpRequest) -> Self {
        Self {
            user: req.extensions().get::<mw::session::User>().cloned(),
            csrf: mw::csrf::current(req),
            flash: req.extensions().get::<mw::flash::Flash>().cloned(),
            headers: req.headers().clone(),
            domain: req.extensions().get::<mw::domain::CustomDomain>().cloned(),
        }
    }

    /// Active slug namespace: verified custom-domain host or "" (main app).
    pub fn namespace(&self) -> String {
        self.domain
            .as_ref()
            .map(|d| d.host.clone())
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Response helpers (the axum IntoResponse tuple vocabulary, ntex edition)
// ---------------------------------------------------------------------------

pub fn html<B: Into<ntex::http::body::Body>>(body: B) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(body)
}

pub fn text_status<B: Into<ntex::http::body::Body>>(status: StatusCode, body: B) -> HttpResponse {
    HttpResponse::Ok().status(status).body(body)
}

pub fn redirect_to(status: StatusCode, location: &str) -> HttpResponse {
    HttpResponse::Ok()
        .status(status)
        .header(header::LOCATION, location)
        .body(ntex::util::Bytes::new())
}

/// Machine-group path predicate (mirrors the axum `machine` Router):
/// /healthz, REST API v1 (+ moderation, device, views), static/public,
/// security.txt, favicon. Everything else is the HTML group (session,
/// flash, CSRF, full CSP).
pub fn is_machine_path(path: &str) -> bool {
    path == "/healthz"
        || path == "/favicon.ico"
        || path == "/.well-known/security.txt"
        || path.starts_with("/api/v1/")
        || path.starts_with("/api/views/")
        || path.starts_with("/static/")
        || path.starts_with("/public/")
}

/// Auth-route path set carrying the 20/min rate limit (auth group).
fn is_auth_path(path: &str) -> bool {
    matches!(
        path,
        "/register" | "/login" | "/logout" | "/forgot" | "/reset" | "/verify" | "/verify-resend"
    ) || path == "/auth/google"
        || path.starts_with("/auth/google/")
}

/// HTML paths behind require_auth (mirrors the axum route_layers).
fn is_authed_path(path: &str) -> bool {
    matches!(
        path,
        "/my-posts"
            | "/assets"
            | "/domains"
            | "/setting"
            | "/setting/domains"
            | "/setting/ai"
            | "/setting/api-key"
            | "/device"
            | "/device/approve"
            | "/device/deny"
    ) || path.starts_with("/domains/")
        || path.starts_with("/admin")
}

// ---------------------------------------------------------------------------
// Filter-chain errors (gate / csrf / guards), rendered as responses.
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum FlowError {
    UnknownDomain,
    /// (status, location)
    Redirect(StatusCode, String),
    Forbidden,
    TooManyRequests,
    CsrfFail,
}

impl std::fmt::Display for FlowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for FlowError {}

impl web::WebResponseError<WorkerState, DefaultError> for FlowError {
    fn error_response(&self, _st: &WorkerState) -> HttpResponse {
        match self {
            FlowError::UnknownDomain => text_status(StatusCode::NOT_FOUND, "Unknown domain"),
            FlowError::Redirect(status, loc) => redirect_to(*status, loc),
            FlowError::Forbidden => text_status(StatusCode::FORBIDDEN, "forbidden"),
            FlowError::TooManyRequests => HttpResponse::Ok()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header("Retry-After", "60")
                .body("too many requests"),
            FlowError::CsrfFail => text_status(StatusCode::BAD_REQUEST, "csrf fail"),
        }
    }
}

// ---------------------------------------------------------------------------
// Filters (inbound, registration order): gate -> session -> flash -> csrf
// -> guards. All keep request state `()`; data travels in extensions.
// ---------------------------------------------------------------------------

async fn gate_filter(
    st: &WorkerState,
    req: WebRequest<()>,
) -> Result<WebRequest<()>, WebError<WorkerState, DefaultError>> {
    let Some(full) = mw::domain::host_header(req.headers()) else {
        // No Host (tests, direct clients): treat as main app.
        return Ok(req);
    };
    let bare = mw::domain::bare_host(&full).to_string();
    if mw::domain::app_hosts(&st.cfg.base_url)
        .iter()
        .any(|h| h == &bare)
    {
        return Ok(req);
    }
    let path = req.path().to_string();

    // Pending verification: only the well-known endpoint may pass.
    if path.starts_with("/.well-known/slugpost-verify/") {
        let hit = st.read(|c| {
            if db::domains::pending_by_host(c, &full)?.is_some() {
                return Ok::<_, rusqlite::Error>(Some(full.clone()));
            }
            if full != bare && db::domains::pending_by_host(c, &bare)?.is_some() {
                return Ok(Some(bare.clone()));
            }
            Ok(None)
        });
        if let Ok(Some(host)) = hit {
            req.extensions_mut()
                .insert(mw::domain::PendingDomain { host });
            return Ok(req);
        }
        // No pending record → fall through to the verified/404 path below.
    }

    // Verified domain (full host first, bare fallback — port is identity).
    let dom = st.read(|c| {
        if let Some(d) = db::domains::by_host(c, &full)? {
            return Ok::<_, rusqlite::Error>(Some(d));
        }
        if full == bare {
            return Ok(None);
        }
        db::domains::by_host(c, &bare)
    });
    let Some(d) = dom.ok().flatten() else {
        return Err(WebError::from_err(FlowError::UnknownDomain));
    };
    req.extensions_mut().insert(mw::domain::CustomDomain {
        host: d.host.clone(),
    });

    // Whitelist: read-only surface serves on the domain.
    if !mw::domain::domain_allowed(&path) {
        let base = st.cfg.base_url.trim_end_matches('/');
        let dest = match req.query_string() {
            q if !q.is_empty() => format!("{base}{path}?{q}"),
            _ => format!("{base}{path}"),
        };
        return Err(WebError::from_err(FlowError::Redirect(
            StatusCode::MOVED_PERMANENTLY,
            dest,
        )));
    }
    Ok(req)
}

async fn session_filter(
    st: &WorkerState,
    req: WebRequest<()>,
) -> Result<WebRequest<()>, WebError<WorkerState, DefaultError>> {
    if is_machine_path(req.path()) {
        return Ok(req);
    }
    let Some(read) = st.read_conn() else {
        return Ok(req);
    };
    let out = mw::session::load(read, req.headers());
    if let Some(u) = out.user {
        req.extensions_mut().insert(u);
    }
    if let Some(hash) = out.expired_hash {
        let pool = st.pool.clone();
        let _ = db::write(&pool, move |c| db::sessions::delete(c, &hash)).await;
    }
    Ok(req)
}

async fn flash_filter(
    _st: &WorkerState,
    req: WebRequest<()>,
) -> Result<WebRequest<()>, WebError<WorkerState, DefaultError>> {
    if is_machine_path(req.path()) {
        return Ok(req);
    }
    if let Some(f) = mw::flash::parse(req.headers()) {
        req.extensions_mut().insert(f);
    }
    Ok(req)
}

const CSRF_BODY_LIMIT: usize = 1024 * 1024;

async fn csrf_filter(
    st: &WorkerState,
    mut req: WebRequest<()>,
) -> Result<WebRequest<()>, WebError<WorkerState, DefaultError>> {
    if is_machine_path(req.path()) {
        return Ok(req);
    }
    // The cookies middleware runs before filters and synthetic-injects a
    // freshly minted token into the Cookie header, so a token is always
    // present here on the HTML group. Fallback mint keeps extensions sane
    // if the middleware is ever bypassed (unit tests).
    let token = req
        .extensions()
        .get::<mw::csrf::CsrfToken>()
        .map(|t| t.0.clone())
        .or_else(|| mw::csrf::token_from(req.headers()))
        .unwrap_or_else(mw::csrf::mint);
    req.extensions_mut()
        .insert(mw::csrf::CsrfToken(token.clone()));

    let enforce = st.cfg.env == "prod";
    let mutating = matches!(
        *req.method(),
        ntex::http::Method::POST
            | ntex::http::Method::PUT
            | ntex::http::Method::PATCH
            | ntex::http::Method::DELETE
    );
    if enforce && mutating && !mw::csrf::header_ok(req.headers(), &token) {
        // Read the body to check the form field, then restore it intact.
        let mut payload = req.take_payload();
        let mut bytes = ntex::util::BytesMut::new();
        let mut overflow = false;
        while let Some(chunk) = payload.recv().await {
            let chunk = chunk.map_err(|_| WebError::from_err(FlowError::CsrfFail))?;
            if bytes.len() + chunk.len() > CSRF_BODY_LIMIT {
                overflow = true;
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        if overflow {
            return Err(WebError::from_err(FlowError::CsrfFail));
        }
        let ok = mw::csrf::body_ok(&bytes, &token);
        req.set_payload(ntex::http::Payload::from_stream(
            futures_util::stream::iter(std::iter::once(Ok::<
                ntex::util::Bytes,
                ntex::http::error::PayloadError,
            >(bytes.freeze()))),
        ));
        if !ok {
            return Err(WebError::from_err(FlowError::CsrfFail));
        }
    }
    Ok(req)
}

async fn guards_filter(
    st: &WorkerState,
    req: WebRequest<()>,
) -> Result<WebRequest<()>, WebError<WorkerState, DefaultError>> {
    let path = req.path().to_string();
    let peer = req.peer_addr();

    // require_auth / require_role (admin paths get the role check too).
    if is_authed_path(&path) {
        let user = req.extensions().get::<mw::session::User>().cloned();
        match user {
            None => {
                return Err(WebError::from_err(FlowError::Redirect(
                    StatusCode::SEE_OTHER,
                    "/login".to_string(),
                )))
            }
            Some(u) if path.starts_with("/admin") && !u.is_admin() => {
                return Err(WebError::from_err(FlowError::Forbidden))
            }
            _ => {}
        }
    }

    // Route rate limits (same buckets as the axum route_layers).
    let over = if is_auth_path(&path) {
        !st.auth_rl.check(req.headers(), peer)
    } else if path.starts_with("/api/views/") {
        !st.view_rl.check(req.headers(), peer)
    } else if path.starts_with("/api/v1/device/") {
        !st.device_rl.check(req.headers(), peer)
    } else {
        false
    };
    if over {
        return Err(WebError::from_err(FlowError::TooManyRequests));
    }
    Ok(req)
}

// ---------------------------------------------------------------------------
// App assembly: middleware (outermost first) + filters + routes.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct OrigCookieless(bool);

pub fn app(
    shared: Shared,
) -> impl ntex::ServiceFactory<
    WorkerState,
    ntex::http::Request,
    Res = ntex::http::Response,
    Error = WebError<WorkerState, DefaultError>,
    InitError = ntex::error::Failure,
> {
    let access_cfg = mw::requestid::AccessLog {
        mode: shared.cfg.access_log,
        trust_proxy: shared.cfg.trust_proxy,
    };
    let app = App::new()
        // JSON body limit: ntex's JsonConfig defaults to 32KB, which 413'd
        // every publish/editor-save/builder payload over 32KB after the
        // migration. 2MB matches the pre-migration Axum DefaultBodyLimit.
        // NOTE: with_config replaces the per-connection WebAppConfig (its
        // host/scheme/addr become the defaults) — safe only because this
        // app never reads ConnectionInfo (own Config base_url, peer_addr
        // from IO, X-Forwarded-Proto handled by hand). Revisit that
        // assumption before ever using ConnectionInfo.
        .with_config(
            web::WebAppConfig::new().set_value(
                web::types::JsonConfig::default().limit(2 * 1024 * 1024),
            ),
        )
        .filter(fn_service_st(gate_filter))
        .filter(fn_service_st(session_filter))
        .filter(fn_service_st(flash_filter))
        .filter(fn_service_st(csrf_filter))
        .filter(fn_service_st(guards_filter))
        // Access log (outermost, mirrors main's axum layer stack).
        .middleware(from_fn(async move |req: WebRequest<()>, next| {
            if access_cfg.mode == mw::requestid::AccessLogMode::Off {
                return next.call(req).await;
            }
            let start = std::time::Instant::now();
            let method = req.method().clone();
            let path = req.path().to_string();
            let peer = req.peer_addr();
            let ip = mw::ip::real_ip(req.headers(), peer, access_cfg.trust_proxy);
            let id = req
                .headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let res = next.call(req).await?;
            let status = res.status().as_u16();
            if mw::requestid::should_log(access_cfg.mode, status) {
                let elapsed_ms = start.elapsed().as_millis() as u64;
                if status >= 500 {
                    if tracing::enabled!(tracing::Level::ERROR) {
                        tracing::error!(request_id = %id, client_ip = %ip, method = %method, path = %path, status, elapsed_ms, "request");
                    }
                } else if status >= 400 {
                    if tracing::enabled!(tracing::Level::WARN) {
                        tracing::warn!(request_id = %id, client_ip = %ip, method = %method, path = %path, status, elapsed_ms, "request");
                    }
                } else if tracing::enabled!(tracing::Level::INFO) {
                    tracing::info!(request_id = %id, client_ip = %ip, method = %method, path = %path, status, elapsed_ms, "request");
                }
            }
            Ok(res)
        }))
        // Request id: echo or generate.
        .middleware(from_fn(async |req: WebRequest<()>, next| {
            let incoming = req.headers().get("x-request-id").and_then(|v| v.to_str().ok()).map(str::to_string);
            let id = mw::requestid::resolve_id(incoming.as_deref());
            let mut res = next.call(req).await?;
            if let Ok(v) = ntex::http::header::HeaderValue::from_str(&id) {
                res.headers_mut().insert(ntex::http::header::HeaderName::from_static("x-request-id"), v);
            }
            Ok(res)
        }))
        // Cookies (HTML group only): mint CSRF token + synthetic-inject it
        // into the request Cookie header so the csrf filter/templates see
        // one consistent token; echo Set-Cookie only when just minted.
        // Also clears a consumed flash cookie on the way out.
        .middleware(from_fn(async |req: WebRequest<()>, next| {
            if is_machine_path(req.path()) {
                return next.call(req).await;
            }
            let cookieless = mw::csrf::token_from(req.headers()).is_none();
            // NOTE: request headers cannot be mutated through the pipeline
            // (ntex Rc-shared head panics on headers_mut). The minted token
            // travels in request extensions instead; the csrf filter reads
            // it from there (falling back to the cookie), and this
            // middleware echoes Set-Cookie on the way out when minted.
            let minted: Option<String> = if cookieless {
                let tok = mw::csrf::mint();
                req.extensions_mut().insert(mw::csrf::CsrfToken(tok.clone()));
                Some(tok)
            } else {
                None
            };
            req.extensions_mut().insert(OrigCookieless(cookieless));
            let flash_present = mw::flash::parse(req.headers()).is_some()
                || crate::cookies::get(req.headers(), mw::flash::FLASH_COOKIE).is_some();
            let mut res = next.call(req).await?;
            if let Some(t) = &minted {
                if let Ok(v) = ntex::http::header::HeaderValue::from_str(&mw::csrf::cookie_header_value(t)) {
                    res.headers_mut().append(header::SET_COOKIE, v);
                }
            }
            if flash_present {
                if let Ok(v) = ntex::http::header::HeaderValue::from_str(&mw::flash::clear_header_value()) {
                    res.headers_mut().append(header::SET_COOKIE, v);
                }
            }
            Ok(res)
        }))
        // Security headers: minimal on machine paths, full CSP stack on HTML.
        .middleware(from_fn(async |req: WebRequest<()>, next| {
            let path = req.path().to_string();
            let machine = is_machine_path(&path);
            let cookieless = req
                .extensions()
                .get::<OrigCookieless>()
                .map(|c| c.0)
                .unwrap_or_else(|| mw::security::cookieless(req.headers()));
            let mut res = next.call(req).await?;
            if machine {
                mw::security::apply_minimal(res.headers_mut());
            } else {
                mw::security::apply_full(res.headers_mut(), &path, cookieless);
            }
            Ok(res)
        }));

    // All routes register through ONE configure() (it transitions
    // App -> AppServices, after which .configure is unavailable).
    let app = app.configure(|cfg: &mut web::ServiceConfig<WorkerState, ()>| {
        cfg.service(web::resource("/healthz").route(web::get().to_with_state(healthz)));
        cfg.service(web::resource("/favicon.ico").route(web::get().to_with_state(favicon)));
        cfg.service(
            web::resource("/.well-known/security.txt").route(web::get().to(errors::security_txt)),
        );
        cfg.service(
            web::resource("/public/{path}*").route(web::get().to_with_state(serve_public)),
        );
        cfg.service(
            web::resource("/static/{path}*").route(web::get().to_with_state(serve_static)),
        );
        cfg.service(web::resource("/").route(web::get().to_with_state(home)));
        cfg.service(
            web::resource("/api/views/{slug}").route(web::post().to_with_state(posts::record_view)),
        );
        api::register_machine(cfg);
        device::register_machine(cfg);
        auth::register(cfg);
        admin::register(cfg);
        pages::register(cfg);
        blog::register(cfg);
        domains::register(cfg);
        media::register(cfg);
        seo::register(cfg);
        setting::register(cfg);
        device::register(cfg);
        ai::register(cfg);
        posts::register(cfg);
    });

    app.default_service(web::to(errors::not_found)).build()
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

/// Percent-decode a captured tail path (ntex leaves `{path}*` captures
/// percent-encoded; axum decoded before matching, so `%2e%2e` arrived as
/// `..`). Decoding here restores the traversal check's view of the path.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn serve_static(s: &WorkerState, _: (), path: web::types::Path<String>) -> HttpResponse {
    let raw = path.into_inner();
    let mut r = serve_file(&s.static_dir, raw.clone()).await;
    mw::security::apply_cache_static(r.headers_mut(), &raw);
    r
}

async fn serve_public(s: &WorkerState, _: (), path: web::types::Path<String>) -> HttpResponse {
    let mut r = serve_file(&s.public_dir, path.into_inner()).await;
    mw::security::apply_cache_public(r.headers_mut());
    r
}

async fn serve_file(dir: &str, raw_path: String) -> HttpResponse {
    let path = percent_decode(&raw_path);
    // Block path traversal (CWE-22): reject any `..` segment plus
    // absolute and Windows-style paths before touching the filesystem.
    // Legit asset names are bare filenames, so this never false-positives.
    let traversal =
        path.starts_with('/') || path.contains('\\') || path.split('/').any(|seg| seg == "..");
    if traversal {
        return text_status(StatusCode::NOT_FOUND, "not found");
    }
    let name = crate::assets::file(&path);
    let full = format!("{}/{}", dir.trim_end_matches('/'), name);
    match tokio::fs::read(&full).await {
        Ok(b) => HttpResponse::Ok().content_type(mime_for(&full)).body(b),
        // Explicit no-store: the cache_* policies key off the URL hash
        // alone, so without this a hashed-looking miss would be served
        // `immutable` — permanently poisoning edge caches with a 404.
        Err(_) => HttpResponse::Ok()
            .status(StatusCode::NOT_FOUND)
            .header(header::CACHE_CONTROL, "no-store")
            .body("not found"),
    }
}

async fn favicon(s: &WorkerState, _: ()) -> HttpResponse {
    let full = format!(
        "{}/{}",
        s.static_dir.trim_end_matches('/'),
        crate::assets::file("favicon.svg")
    );
    match tokio::fs::read(&full).await {
        Ok(b) => HttpResponse::Ok()
            .content_type("image/svg+xml")
            .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
            .body(b),
        // Same poison-404 guard as serve_static (hashed URL, missing file).
        Err(_) => HttpResponse::Ok()
            .status(StatusCode::NOT_FOUND)
            .header(header::CACHE_CONTROL, "no-store")
            .body("not found"),
    }
}

async fn home(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let Some(dom) = ctx.domain.clone() else {
        // Main app: the landing page. Fully static (no user, no form), so
        // browsers and Cloudflare may cache it — custom-domain `/` below
        // stays dynamic and keeps the stack's `private, no-store`.
        return HttpResponse::Ok()
            .header(header::CACHE_CONTROL, "public, max-age=3600, s-maxage=3600")
            .content_type("text/html; charset=utf-8")
            .body(templates::s(templates::LandingT));
    };
    // Custom domain: homepage post when one is selected, else the
    // domain's public post index (never the main-app landing page).
    let host = dom.host.clone();
    let row = s.read(|c| db::domains::by_host(c, &host)).unwrap_or(None);
    let Some(d) = row else {
        // The gate 404s unknown hosts before we get here; belt-and-braces.
        return text_status(StatusCode::NOT_FOUND, "Unknown domain");
    };
    if !d.homepage_slug.is_empty() {
        return posts::render_post(s, &ctx, d.homepage_slug).await;
    }
    let host2 = d.host.clone();
    let items = s
        .read(|c| {
            Ok::<_, rusqlite::Error>(
                db::posts::list_by_domain(c, &host2)?
                    .into_iter()
                    .filter(|p| p.is_visible(posts::now_secs()) && p.visibility == "public")
                    .map(|p| {
                        let mut desc = p.description.clone();
                        if desc.trim().is_empty() {
                            desc = crate::markdown::preview(&p.content, 160);
                        }
                        let title = if p.title.trim().is_empty() {
                            "Untitled".to_string()
                        } else {
                            p.title.clone()
                        };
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
        .unwrap_or_default();
    let total = items.len();
    let body = templates::s(templates::DomainIndexT {
        host: d.host,
        has_posts: !items.is_empty(),
        total_posts: total,
        items,
    });
    html(templates::slug_page(
        &ctx.csrf,
        posts::slug_user(&ctx),
        "",
        body,
    ))
}

async fn healthz(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ping_ok = match s.read_conn() {
        Some(conn) => db::ping_conn(conn).is_ok(),
        None => false,
    };
    if !ping_ok {
        if wants_json(Some(req.query_string()), req.headers()) {
            return HttpResponse::Ok()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .content_type("application/json")
                .body("{\"status\":\"unhealthy\",\"error\":\"db ping failed\"}");
        }
        return text_status(StatusCode::SERVICE_UNAVAILABLE, "unhealthy");
    }
    if wants_json(Some(req.query_string()), req.headers()) {
        let mut body = format!(
            "{{\"status\":\"ok\",\"env\":{:?},\"uptime\":{:?}",
            s.cfg.env,
            uptime(s)
        );
        if let Ok(n) = s.read(db::jobs::count) {
            body.push_str(&format!(",\"queue_depth\":{n}"));
        }
        body.push('}');
        return HttpResponse::Ok()
            .content_type("application/json")
            .body(body);
    }
    text_status(StatusCode::OK, "ok")
}

/// JSON when `?format=json` or `Accept: application/json` (mirrors Go wantsJSON).
pub(crate) fn wants_json(query: Option<&str>, headers: &ntex::http::HeaderMap) -> bool {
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
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|part| part.trim().split(';').next().unwrap_or("").trim() == "application/json")
}

/// Truncated-second uptime like Go (`1m2s`, never sub-second noise).
fn uptime(s: &Shared) -> String {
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
    use ntex::http::StatusCode;

    #[ntex::test]
    async fn home_is_landing() {
        let mut t = testsupport::T::new(true).await;
        let (s, b) = t.get("/").await;
        assert!(
            s == StatusCode::OK && b.contains("Publish") && b.contains("markdown"),
            "{b}"
        );
        assert!(b.contains("/publish") && b.contains("SlugPost"), "{b}");
        // No-JS fallback: direct links work standalone.
        let mut t = testsupport::T::login("home@t.id").await;
        let (s, b) = t.get("/").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("/publish"), "{b}");
    }

    #[ntex::test]
    async fn healthz_ok() {
        let mut t = testsupport::T::new(true).await;
        let (s, b) = t.get("/healthz").await;
        assert!(s == StatusCode::OK && b == "ok", "{b}");
    }

    #[ntex::test]
    async fn health_json_has_queue_depth() {
        let mut t = testsupport::T::new(true).await;
        // ?format=json
        let (s, h, b) = t.get_full("/healthz?format=json").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h.get("content-type").unwrap(), "application/json");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["status"], "ok");
        assert!(
            v.get("queue_depth").is_some(),
            "health must include queue_depth, got {b}"
        );
        // Accept: application/json
        let (s, _, b) = t
            .get_with_headers("/healthz", &[("accept", "application/json; charset=utf-8")])
            .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert!(
            v.get("queue_depth").is_some(),
            "accept json must include queue_depth"
        );
    }

    #[ntex::test]
    async fn theme_toggle_present() {
        // Slug shell pages carry the dark toggle + pre-paint script.
        let mut t = testsupport::T::new(true).await;
        let (s, b) = t.get("/publish").await;
        assert_eq!(s, StatusCode::OK);
        for want in [
            "theme.js",
            "id=\"theme-toggle\"",
            "aria-label=\"Toggle dark mode\"",
        ] {
            assert!(b.contains(want), "publish must contain {want}");
        }
    }

    #[ntex::test]
    async fn forms_use_novalidate() {
        // Native browser bubbles would shadow our designed server-side
        // per-field errors — forms must opt out (novalidate).
        let mut t = testsupport::T::new(true).await;
        // login/register are Google-only standalone pages (no forms).
        for uri in ["/forgot", "/reset?token=x", "/verify-resend"] {
            let (s, b) = t.get(uri).await;
            assert!(
                s == StatusCode::OK && b.contains("novalidate"),
                "{uri}: {b}"
            );
        }
    }

    #[ntex::test]
    async fn static_hit_and_miss() {
        let mut t = testsupport::T::new(true).await;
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

    #[ntex::test]
    async fn static_traversal_blocked() {
        // CWE-22: encoded `..` must not escape the static dir (regression:
        // /static/%2e%2e/Cargo.toml once returned 200 with file contents).
        // canary.txt lives ONLY in the parent of the static dir.
        let mut t = testsupport::T::new(true).await;
        let parent = std::path::Path::new(&t.state.static_dir)
            .parent()
            .unwrap()
            .to_path_buf();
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

    #[ntex::test]
    async fn nested_public_and_static_paths() {
        // Regression: ntex tail syntax is `{path}*`, not `{path:.*}` — the
        // regex form matched single segments only, so nested files
        // (e.g. /public/blog-thumbs/<slug>.jpg og:image thumbs and
        // /media/<key> proxy objects) 404'd through the fallback page.
        let mut t = testsupport::T::new(true).await;
        let pub_sub = std::path::Path::new(&t.state.public_dir).join("blog-thumbs");
        std::fs::create_dir_all(&pub_sub).unwrap();
        std::fs::write(pub_sub.join("nested.jpg"), b"fake-jpeg").unwrap();
        let (s, h, b) = t.get_full("/public/blog-thumbs/nested.jpg").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b.as_bytes(), b"fake-jpeg");
        assert_eq!(h.get("content-type").unwrap(), "image/jpeg");
        assert_eq!(h.get("cache-control").unwrap(), "public, max-age=86400");
        // Traversal through the tail capture is still blocked.
        let parent = std::path::Path::new(&t.state.public_dir).parent().unwrap().to_path_buf();
        std::fs::write(parent.join("canary.txt"), "CANARY").unwrap();
        let (s, b) = t.get("/public/blog-thumbs/%2e%2e%2fcanary.txt").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(!b.contains("CANARY"), "{b}");
    }

    #[ntex::test]
    async fn cache_contract_machine_vs_html() {
        let mut t = testsupport::T::new(true).await;
        // Static HTML entry points: shared-cacheable (no user, no form) so
        // Cloudflare can serve HITs; the s-maxage is the edge signal.
        let (s, h, _) = t.get_full("/").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            h.get("content-security-policy").is_some(),
            "HTML must carry CSP"
        );
        assert_eq!(
            h.get("cache-control").unwrap(),
            "public, max-age=3600, s-maxage=3600"
        );
        // Dynamic HTML pages: full CSP + private, no-store (personalized + CSRF forms).
        let (_, h, _) = t.get_full("/login").await;
        assert_eq!(h.get("cache-control").unwrap(), "private, no-store");
        // Machine endpoints: minimal headers, no cookies, no CSP.
        for uri in [
            "/healthz",
            "/.well-known/security.txt",
            "/static/app.js",
            "/public/slugpost-icon-new-48.png",
            "/favicon.ico",
        ] {
            let (s, h, _) = t.get_full(uri).await;
            assert_eq!(s, StatusCode::OK, "{uri}");
            assert!(
                h.get("content-security-policy").is_none(),
                "{uri} must not carry CSP"
            );
            assert!(h.get("set-cookie").is_none(), "{uri} must not set cookies");
        }
        // Truly static bytes may be shared-cached; health checks must not.
        let (_, h, _) = t.get_full("/.well-known/security.txt").await;
        assert_eq!(h.get("cache-control").unwrap(), "public, max-age=3600");
        let (_, h, _) = t.get_full("/healthz").await;
        assert!(
            h.get("cache-control").is_none(),
            "healthz must not declare cacheability"
        );
        // /public/* brand assets: bounded 1-day shared cache (no content
        // hash in the filename, so never immutable).
        let (_, h, _) = t.get_full("/public/slugpost-icon-new-48.png").await;
        assert_eq!(h.get("cache-control").unwrap(), "public, max-age=86400");
        // Favicon: hashed bytes served immutable (mirrors Go's /favicon.ico).
        let (s, h, b) = t.get_full("/favicon.ico").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("<svg"), "favicon body");
        assert_eq!(
            h.get("cache-control").unwrap(),
            "public, max-age=31536000, immutable"
        );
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
        assert_eq!(super::mime_for("a.webp"), "image/webp");
        assert_eq!(super::mime_for("a.ico"), "image/x-icon");
        assert_eq!(super::mime_for("a.woff2"), "font/woff2");
        assert_eq!(super::mime_for("a.woff"), "font/woff");
        assert_eq!(super::mime_for("a.json"), "application/json");
        assert_eq!(super::mime_for("a.md"), "text/markdown; charset=utf-8");
        assert_eq!(super::mime_for("a.bin"), "application/octet-stream");
        assert_eq!(super::mime_for("index.json"), "application/json");
        assert_eq!(super::mime_for("SKILL.md"), "text/markdown; charset=utf-8");
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::{fmt_uptime, testsupport, wants_json};
    use ntex::http::{HeaderMap, StatusCode};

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
        h.insert(
            ntex::http::header::ACCEPT,
            "application/json".parse().unwrap(),
        );
        assert!(wants_json(None, &h));
        assert!(!wants_json(None, &HeaderMap::new()));
        let mut h2 = HeaderMap::new();
        h2.insert(ntex::http::header::ACCEPT, "text/html".parse().unwrap());
        assert!(!wants_json(None, &h2));
    }

    #[ntex::test]
    async fn healthz_broken_db_is_503() {
        let t0 = testsupport::T::new(true).await;
        let mut state = t0.state.clone();
        // Broken pool: read connections fail -> ping fails -> 503.
        state.pool = crate::db::broken_for_test("/proc/definitely-not-here-12345/x.db");
        let mut t = testsupport::T::anon(&state).await;
        let (s, b) = t.get("/healthz").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(b, "unhealthy");
        let (s, _, b) = t.get_full("/healthz?format=json").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert!(b.contains("db ping failed"), "{b}");
    }

    #[ntex::test]
    async fn health_json_without_jobs_table_has_no_queue_depth() {
        let t0 = testsupport::T::new(true).await;
        let pool = t0.state.pool.clone();
        crate::db::write(&pool, |c| c.execute_batch("DROP TABLE jobs"))
            .await
            .unwrap();
        let mut t = testsupport::T::anon(&t0.state).await;
        let (s, b) = t.get_json("/healthz").await;
        assert_eq!(s, StatusCode::OK);
        assert!(!b.contains("queue_depth"), "{b}");
    }

    #[ntex::test]
    async fn healthz_started_at_uptime() {
        let t0 = testsupport::T::new(true).await;
        let mut state = t0.state.clone();
        state.started_at = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(90))
            .unwrap_or_else(std::time::Instant::now);
        let mut t = testsupport::T::anon(&state).await;
        let (s, _h, b) = t.get_full("/healthz?format=json").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("1m30s"), "{b}");
    }
}
