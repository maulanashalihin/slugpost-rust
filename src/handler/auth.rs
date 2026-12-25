use std::collections::HashMap;

use ntex::http::{header, HeaderMap, StatusCode};
use ntex::web::{self, HttpRequest, HttpResponse};
use serde::Deserialize;

use super::{html, Ctx, WorkerState};
use crate::{auth, db, middleware as mw, templates};

pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(
        web::resource("/register")
            .route(web::get().to_with_state(register_page))
            .route(web::post().to_with_state(register_post)),
    );
    cfg.service(
        web::resource("/login")
            .route(web::get().to_with_state(login_page))
            .route(web::post().to_with_state(login_post)),
    );
    cfg.service(web::resource("/logout").route(web::post().to_with_state(logout)));
    cfg.service(web::resource("/auth/google").route(web::get().to_with_state(google_login)));
    cfg.service(
        web::resource("/auth/google/callback").route(web::get().to_with_state(google_callback)),
    );
    cfg.service(
        web::resource("/forgot")
            .route(web::get().to_with_state(forgot_page))
            .route(web::post().to_with_state(forgot_post)),
    );
    cfg.service(
        web::resource("/reset")
            .route(web::get().to_with_state(reset_page))
            .route(web::post().to_with_state(reset_post)),
    );
    cfg.service(web::resource("/verify").route(web::get().to_with_state(verify)));
    cfg.service(
        web::resource("/verify-resend")
            .route(web::get().to_with_state(verify_resend_page))
            .route(web::post().to_with_state(verify_resend_post)),
    );
}

type Resp = HttpResponse;

fn resp(status: StatusCode, headers: HeaderMap, body: String) -> HttpResponse {
    let mut r = HttpResponse::Ok()
        .status(status)
        .content_type("text/html; charset=utf-8")
        .body(body);
    for (k, v) in headers.iter() {
        if *k == header::SET_COOKIE {
            r.headers_mut().append(k.clone(), v.clone());
        } else {
            r.headers_mut().insert(k.clone(), v.clone());
        }
    }
    r
}

fn redirect(loc: &str, mut headers: HeaderMap) -> Resp {
    headers.insert(header::LOCATION, loc.parse().unwrap());
    resp(StatusCode::SEE_OTHER, headers, String::new())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn set_session(
    headers: &mut HeaderMap,
    raw: &str,
    expires_at: i64,
    cfg: &crate::config::Config,
    req_headers: &HeaderMap,
) {
    // Secure only on prod + real TLS (direct or via the
    // X-Forwarded-Proto proxy header) — a Secure cookie over plain HTTP never comes back.
    let secure = cfg.env == "prod"
        && req_headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            == Some("https");
    // Cookie expiry follows DB expiry (remember-me extends both).
    let max_age = (expires_at - now_secs()).max(0);
    let mut c =
        format!("{SESSION_COOKIE}={raw}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}");
    if secure {
        c.push_str("; Secure");
    }
    headers.append(header::SET_COOKIE, c.parse().unwrap());
}

use crate::auth::token::SESSION_COOKIE;

fn clear_session(headers: &mut HeaderMap) {
    headers.append(
        header::SET_COOKIE,
        format!("{SESSION_COOKIE}=; Path=/; Max-Age=0")
            .parse()
            .unwrap(),
    );
}

fn logged_in(ctx: &Ctx) -> bool {
    ctx.user.is_some()
}

/// Post-auth redirect target. Only same-origin absolute paths (never
/// `//evil` or schemes) — used by the claim flow (`/claim/:slug?token=`).
pub(crate) fn safe_next(raw: &str) -> &str {
    let t = raw.trim();
    let out = if t.starts_with('/') && !t.starts_with("//") {
        t
    } else {
        "/"
    };
    debug_assert!(out == "/" || (out.starts_with('/') && !out.starts_with("//")));
    out
}

// --- register ---
async fn register_page(_s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let qs = req.query_string();
    let next = if qs.is_empty() {
        String::new()
    } else {
        qs.split('&')
            .find_map(|p| {
                let mut kv = p.splitn(2, '=');
                (kv.next() == Some("next")).then(|| kv.next().unwrap_or("").to_string())
            })
            .unwrap_or_default()
    };
    if logged_in(&ctx) {
        let h = HeaderMap::new();
        return redirect(safe_next(&next), h);
    }
    // Google-only standalone page (AuthLayout port) — no slugpost shell.
    html(templates::s(templates::RegisterT {
        top: String::new(),
        flash_err: flash_err(&ctx),
        next,
    }))
}

#[derive(Deserialize, Default)]
struct RegisterForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    next: String,
}

async fn register_post(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    f: web::types::Form<RegisterForm>,
) -> Resp {
    let ctx = Ctx::from_request(&req);
    let f = f.into_inner();
    let mut headers = HeaderMap::new();
    let errs = crate::validate::register(&f.email, &f.password);
    if !errs.is_empty() {
        let b = templates::s(templates::RegisterT {
            top: String::new(),
            flash_err: flash_err(&ctx),
            next: String::new(),
        });
        return resp(StatusCode::OK, headers, b);
    }
    let hash = match auth::password::hash(&f.password) {
        Ok(h) => h,
        Err(_) => {
            return resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                headers,
                "hash fail".to_string(),
            )
        }
    };
    let pool = s.pool.clone();
    let email = f.email.clone();
    let mut name = f.name.trim().to_string();
    name.truncate(60);
    let created: Result<i64, String> = db::write(&pool, move |c| {
        db::users::create(c, &email, &name, &hash).map_err(|e| e.to_string())
    })
    .await;
    let uid = match created {
        Ok(id) => id,
        Err(_) => {
            let b = templates::s(templates::RegisterT {
                top: String::new(),
                flash_err: flash_err(&ctx),
                next: String::new(),
            });
            return resp(StatusCode::OK, headers, b);
        }
    };
    if !s.cfg.require_email_verification {
        let (raw, hash_tok) = auth::token::new_token();
        let exp = db::sessions::expiry_secs(auth::token::SESSION_TTL_SECS);
        let pool2 = s.pool.clone();
        let wrote = db::write(&pool2, move |c| {
            db::sessions::create(c, &hash_tok, uid, exp)
        })
        .await;
        if wrote.is_err() {
            return resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                HeaderMap::new(),
                "registration failed".to_string(),
            );
        }
        set_session(&mut headers, &raw, exp, &s.cfg, &ctx.headers);
        mw::flash::set_flash(&mut headers, "success", "Welcome, you are registered!");
        let dest = safe_next(&f.next).to_string();
        return redirect(&dest, headers);
    }
    let (raw, hash_tok) = auth::token::new_token();
    let pool2 = s.pool.clone();
    let wrote = db::write(&pool2, move |c| {
        db::verifications::create_verification(c, &hash_tok, uid)
    })
    .await;
    if wrote.is_err() {
        return resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            headers,
            "registration failed".to_string(),
        );
    }
    let link = format!("{}/verify?token={raw}", s.cfg.base_url);
    let html = format!("<p>Click the link below to verify your email (valid for 24 hours):</p><p><a href=\"{link}\">{link}</a></p>");
    crate::jobs::send_mail(
        &s.pool,
        &s.mail,
        &f.email,
        "Verify your SlugPost account",
        &html,
        &link,
    )
    .await;
    mw::flash::set_flash(
        &mut headers,
        "info",
        "Account created — check your email to verify it.",
    );
    // Keep the claim return URL across the email-verification hop: the
    // login page threads it into the Google button / login form.
    let dest = if f.next.is_empty() {
        "/login".to_string()
    } else {
        format!("/login?next={}", f.next)
    };
    redirect(&dest, headers)
}

/// Error flash for the standalone Google-only auth pages (they render
/// outside the slugpost shell, so the layout toast can't show it).
fn flash_err(ctx: &Ctx) -> String {
    match &ctx.flash {
        Some(f) if f.kind == "error" => f.msg.clone(),
        _ => String::new(),
    }
}

// --- login ---
async fn login_page(_s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let qs = req.query_string();
    let next = if qs.is_empty() {
        String::new()
    } else {
        qs.split('&')
            .find_map(|p| {
                let mut kv = p.splitn(2, '=');
                (kv.next() == Some("next")).then(|| kv.next().unwrap_or("").to_string())
            })
            .unwrap_or_default()
    };
    if logged_in(&ctx) {
        let h = HeaderMap::new();
        return redirect(safe_next(&next), h);
    }
    // Google-only standalone page (AuthLayout port) — no slugpost shell.
    html(templates::s(templates::LoginT {
        top: String::new(),
        flash_err: flash_err(&ctx),
        next,
    }))
}

#[derive(Deserialize, Default)]
struct LoginForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    remember: String,
    #[serde(default)]
    next: String,
}

async fn login_post(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    f: web::types::Form<LoginForm>,
) -> Resp {
    let ctx = Ctx::from_request(&req);
    let f = f.into_inner();
    let mut headers = HeaderMap::new();
    // Shape errors stay per-field; auth failures stay top-level (Go: TopError).
    let shape = crate::validate::login_format(&f.email, &f.password);
    if !shape.is_empty() {
        let b = templates::s(templates::LoginT {
            top: String::new(),
            flash_err: flash_err(&ctx),
            next: String::new(),
        });
        return resp(StatusCode::OK, headers, b);
    }
    let top = |_c: &Ctx, msg: &str| {
        let b = templates::s(templates::LoginT {
            top: msg.into(),
            flash_err: flash_err(&ctx),
            next: String::new(),
        });
        resp(StatusCode::OK, HeaderMap::new(), b)
    };
    let _pool = s.pool.clone();
    let email = f.email.clone();
    let row = s.read(move |c| db::users::by_email(c, &email).map_err(|e| e.to_string()));
    let u = match row {
        Ok(Some(u)) if auth::password::verify(&u.password_hash, &f.password) => u,
        _ => return top(&ctx, "wrong email or password"),
    };
    if s.cfg.require_email_verification && !u.verified {
        return top(
            &ctx,
            "please verify your email first — check your inbox (dev: see server log)",
        );
    }
    let (raw, hash_tok) = auth::token::new_token();
    // remember me: 90 days vs 24h session. Cookie expiry follows DB expiry.
    let ttl = if f.remember == "1" {
        auth::token::REMEMBER_TTL_SECS
    } else {
        auth::token::LOGIN_TTL_SECS
    };
    let exp = db::sessions::expiry_secs(ttl);
    let pool2 = s.pool.clone();
    let wrote = db::write(&pool2, move |c| {
        db::sessions::create(c, &hash_tok, u.id, exp)
    })
    .await;
    if wrote.is_err() {
        return resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            headers,
            "login failed".to_string(),
        );
    }
    set_session(&mut headers, &raw, exp, &s.cfg, &ctx.headers);
    let dest = safe_next(&f.next).to_string();
    redirect(&dest, headers)
}

async fn logout(s: &WorkerState, _: (), req: HttpRequest) -> Resp {
    let mut headers = HeaderMap::new();
    if let Some(raw) = crate::cookies::get(req.headers(), SESSION_COOKIE) {
        let hash = auth::token::hash_token(&raw);
        let pool = s.pool.clone();
        let _ = db::write(&pool, move |c| db::sessions::delete(c, &hash)).await;
    }
    clear_session(&mut headers);
    mw::flash::set_flash(&mut headers, "info", "Logged out.");
    redirect("/", headers)
}

// --- Google OAuth (register-or-login) ---
// Zero-dependency flow (plain HTTPS against Google's endpoints, short-lived
// state cookie for CSRF), mirroring slugpost Go handler/oauth.go and dulak's
// google-oauth.routes.ts. Disabled when GOOGLE_CLIENT_ID/SECRET are unset:
// the button hides and the routes answer 400.

const OAUTH_STATE_COOKIE: &str = "oauth_state";
const OAUTH_NEXT_COOKIE: &str = "oauth_next";

/// Google endpoints. `GOOGLE_*_URL` env overrides exist for tests only
/// (httptest-style local servers — no network in unit tests).
fn google_auth_url() -> String {
    std::env::var("GOOGLE_AUTH_URL")
        .unwrap_or_else(|_| "https://accounts.google.com/o/oauth2/v2/auth".into())
}
fn google_token_url() -> String {
    std::env::var("GOOGLE_TOKEN_URL")
        .unwrap_or_else(|_| "https://oauth2.googleapis.com/token".into())
}
fn google_userinfo_url() -> String {
    std::env::var("GOOGLE_USERINFO_URL")
        .unwrap_or_else(|_| "https://www.googleapis.com/oauth2/v2/userinfo".into())
}

fn google_redirect_uri(cfg: &crate::config::Config) -> String {
    format!(
        "{}/auth/google/callback",
        cfg.base_url.trim_end_matches('/')
    )
}

fn set_oauth_state(
    headers: &mut HeaderMap,
    state: &str,
    cfg: &crate::config::Config,
    req_headers: &HeaderMap,
) {
    // Secure only on prod + real TLS (direct or via the
    // X-Forwarded-Proto proxy header) — mirrors set_session above.
    let secure = cfg.env == "prod"
        && req_headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            == Some("https");
    let mut c =
        format!("{OAUTH_STATE_COOKIE}={state}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600");
    if secure {
        c.push_str("; Secure");
    }
    headers.append(header::SET_COOKIE, c.parse().unwrap());
}

/// Remember a same-origin post-login destination (e.g. a claim link)
/// across the Google round-trip. Filtered by safe_next on write and read.
fn set_oauth_next(
    headers: &mut HeaderMap,
    next: &str,
    cfg: &crate::config::Config,
    req_headers: &HeaderMap,
) {
    let dest = safe_next(next);
    if dest == "/" {
        return;
    }
    let secure = cfg.env == "prod"
        && req_headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            == Some("https");
    let mut c = format!("{OAUTH_NEXT_COOKIE}={dest}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600");
    if secure {
        c.push_str("; Secure");
    }
    headers.append(header::SET_COOKIE, c.parse().unwrap());
}

fn clear_oauth_state(headers: &mut HeaderMap) {
    headers.append(
        header::SET_COOKIE,
        format!("{OAUTH_STATE_COOKIE}=; Path=/; Max-Age=0")
            .parse()
            .unwrap(),
    );
}

fn google_auth_redirect(cfg: &crate::config::Config, state: &str) -> String {
    let q = [
        ("client_id", cfg.google_client_id.clone()),
        ("redirect_uri", google_redirect_uri(cfg)),
        ("response_type", "code".into()),
        ("scope", "openid email profile".into()),
        ("state", state.to_string()),
        ("prompt", "select_account".into()),
    ];
    let query: Vec<String> = q
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding(k), urlencoding(v)))
        .collect();
    format!("{}?{}", google_auth_url(), query.join("&"))
}

fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

struct GoogleProfile {
    id: String,
    email: String,
    name: String,
}

async fn exchange_code(
    code: &str,
    client_id: &str,
    secret: &str,
    redirect_uri: &str,
) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(google_token_url())
        .form(&[
            ("code", code),
            ("client_id", client_id),
            ("client_secret", secret),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err("google oauth: token exchange failed".into());
    }
    let data: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    data.get("access_token")
        .and_then(|v| v.as_str())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "google oauth: token exchange returned no access token".to_string())
}

async fn fetch_google_profile(access_token: &str) -> Result<GoogleProfile, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(google_userinfo_url())
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err("google oauth: profile fetch failed".into());
    }
    let data: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let id = data
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let email = data
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    let email = email.trim().to_string();
    if id.is_empty() || email.is_empty() {
        return Err("google oauth: profile is missing id/email".into());
    }
    let mut name = data
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() {
        name = email.split('@').next().unwrap_or("user").to_string();
    }
    if name.chars().count() > 60 {
        name = name.chars().take(60).collect();
    }
    Ok(GoogleProfile { id, email, name })
}

/// Find by google_id, link by email, else create a verified user
/// (empty password_hash: OAuth-only until forgot-password sets one).
async fn find_or_create_google(pool: &db::Pool, profile: GoogleProfile) -> Result<i64, String> {
    db::write(pool, move |c| {
        if let Some(u) = db::users::by_google_id(c, &profile.id).map_err(|e| e.to_string())? {
            return Ok(u.id);
        }
        if let Some(u) = db::users::by_email(c, &profile.email).map_err(|e| e.to_string())? {
            if let Some(ref gid) = u.google_id {
                if gid != &profile.id {
                    return Err(
                        "google oauth: email is already linked to a different Google account"
                            .to_string(),
                    );
                }
            } else {
                db::users::link_google(c, u.id, &profile.id).map_err(|e| e.to_string())?;
            }
            return Ok(u.id);
        }
        db::users::create_google(c, &profile.email, &profile.name, &profile.id)
            .map_err(|e| e.to_string())
    })
    .await
}

async fn google_login(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    q: web::types::Query<HashMap<String, String>>,
) -> Resp {
    let ctx = Ctx::from_request(&req);
    let q = q.into_inner();
    let mut headers = HeaderMap::new();
    if !s.cfg.google_enabled() {
        return resp(
            StatusCode::BAD_REQUEST,
            headers,
            "Google OAuth is not configured".to_string(),
        );
    }
    let (state, _) = auth::token::new_token();
    set_oauth_state(&mut headers, &state, &s.cfg, &ctx.headers);
    set_oauth_next(
        &mut headers,
        q.get("next").map(String::as_str).unwrap_or(""),
        &s.cfg,
        &ctx.headers,
    );
    redirect(&google_auth_redirect(&s.cfg, &state), headers)
}

#[derive(Deserialize, Default)]
struct GoogleCallbackQuery {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: String,
}

async fn google_callback(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    q: web::types::Query<GoogleCallbackQuery>,
) -> Resp {
    let ctx = Ctx::from_request(&req);
    let q = q.into_inner();
    let mut headers = HeaderMap::new();
    let stored = crate::cookies::get(&ctx.headers, OAUTH_STATE_COOKIE).unwrap_or_default();
    let next = crate::cookies::get(&ctx.headers, OAUTH_NEXT_COOKIE).unwrap_or_default();
    clear_oauth_state(&mut headers);
    headers.append(
        header::SET_COOKIE,
        format!("{OAUTH_NEXT_COOKIE}=; Path=/; Max-Age=0")
            .parse()
            .unwrap(),
    );
    let fail = |mut headers: HeaderMap| {
        mw::flash::set_flash(
            &mut headers,
            "error",
            "Google sign-in failed. Please try again or use email.",
        );
        redirect("/login", headers)
    };
    if !q.error.is_empty()
        || q.code.is_empty()
        || q.state.is_empty()
        || stored.is_empty()
        || q.state != stored
    {
        return fail(headers);
    }
    let redirect_uri = google_redirect_uri(&s.cfg);
    let profile = match exchange_code(
        &q.code,
        &s.cfg.google_client_id,
        &s.cfg.google_client_secret,
        &redirect_uri,
    )
    .await
    {
        Ok(token) => match fetch_google_profile(&token).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "google profile fetch failed");
                return fail(headers);
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "google token exchange failed");
            return fail(headers);
        }
    };
    let user_id = match find_or_create_google(&s.pool, profile).await {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(error = %e, "google find-or-create failed");
            return fail(headers);
        }
    };
    let (raw, hash_tok) = auth::token::new_token();
    let exp = db::sessions::expiry_secs(auth::token::SESSION_TTL_SECS);
    let pool2 = s.pool.clone();
    let wrote = db::write(&pool2, move |c| {
        db::sessions::create(c, &hash_tok, user_id, exp)
    })
    .await;
    if wrote.is_err() {
        return resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            headers,
            "login failed".to_string(),
        );
    }
    // Re-set the session cookie AFTER clearing oauth state: two Set-Cookie
    // headers coexist fine (append, not insert).
    set_session(&mut headers, &raw, exp, &s.cfg, &ctx.headers);
    redirect(safe_next(&next), headers)
}
// --- forgot / reset ---
async fn forgot_page(_s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    if logged_in(&ctx) {
        return redirect("/", HeaderMap::new());
    }
    html(templates::s(templates::ForgotT {
        sent: false,
        csrf: ctx.csrf.clone(),
        email: String::new(),
        email_err: String::new(),
    }))
}

#[derive(Deserialize, Default)]
struct ForgotForm {
    #[serde(default)]
    email: String,
}

async fn forgot_post(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    f: web::types::Form<ForgotForm>,
) -> Resp {
    let ctx = Ctx::from_request(&req);
    let f = f.into_inner();
    let headers = HeaderMap::new();
    if !crate::validate::required(&f.email) || !crate::validate::is_email(&f.email) {
        let b = templates::s(templates::ForgotT {
            sent: false,
            csrf: ctx.csrf.clone(),
            email: f.email.clone(),
            email_err: "email invalid".into(),
        });
        return resp(StatusCode::OK, headers, b);
    }
    let _pool = s.pool.clone();
    let email = f.email.clone();
    if let Ok(Some(u)) = s.read(move |c| db::users::by_email(c, &email).map_err(|e| e.to_string()))
    {
        let (raw, hash_tok) = auth::token::new_token();
        let uid = u.id;
        let pool2 = s.pool.clone();
        let wrote = db::write(&pool2, move |c| db::resets::create_reset(c, &hash_tok, uid)).await;
        if wrote.is_err() {
            return resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                HeaderMap::new(),
                "request failed".to_string(),
            );
        }
        let link = format!("{}/reset?token={raw}", s.cfg.base_url);
        let html = format!("<p>Click the link below to reset your password (valid for 1 hour):</p><p><a href=\"{link}\">{link}</a></p>");
        crate::jobs::send_mail(
            &s.pool,
            &s.mail,
            &f.email,
            "Reset your SlugPost password",
            &html,
            &link,
        )
        .await;
    }
    let b = templates::s(templates::ForgotT {
        sent: true,
        csrf: ctx.csrf.clone(),
        email: String::new(),
        email_err: String::new(),
    });
    resp(StatusCode::OK, headers, b)
}

async fn reset_page(
    _s: &WorkerState,
    _: (),
    req: HttpRequest,
    q: web::types::Query<HashMap<String, String>>,
) -> HttpResponse {
    let token = q.into_inner().get("token").cloned().unwrap_or_default();
    let ctx = Ctx::from_request(&req);
    html(templates::s(templates::ResetT {
        csrf: ctx.csrf.clone(),
        token,
        password_err: String::new(),
        top: String::new(),
    }))
}

#[derive(Deserialize, Default)]
struct ResetForm {
    #[serde(default)]
    token: String,
    #[serde(default)]
    password: String,
}

async fn reset_post(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    f: web::types::Form<ResetForm>,
) -> Resp {
    let ctx = Ctx::from_request(&req);
    let f = f.into_inner();
    let mut headers = HeaderMap::new();
    let shape = crate::validate::password_change(&f.token, &f.password);
    if !shape.is_empty() {
        // Token problems are top-level; password problems stay per-field.
        let top = if !shape.contains_key("token") {
            ""
        } else {
            crate::validate::get(&shape, "token")
        };
        let b = templates::s(templates::ResetT {
            csrf: ctx.csrf.clone(),
            token: f.token.clone(),
            password_err: crate::validate::get(&shape, "password").to_string(),
            top: top.to_string(),
        });
        return resp(StatusCode::OK, HeaderMap::new(), b);
    }
    let bad = |msg: &str| {
        let b = templates::s(templates::ResetT {
            csrf: ctx.csrf.clone(),
            token: f.token.clone(),
            password_err: String::new(),
            top: msg.into(),
        });
        resp(StatusCode::OK, HeaderMap::new(), b)
    };
    let _pool = s.pool.clone();
    let h = auth::token::hash_token(&f.token);
    let row = s.read(move |c| db::resets::get_reset(c, &h).map_err(|e| e.to_string()));
    let uid = match db::resets::valid(row.unwrap_or(None)) {
        Some(uid) => uid,
        None => return bad("token expired or already used"),
    };
    let hash = match auth::password::hash(&f.password) {
        Ok(h) => h,
        Err(_) => {
            return resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                headers,
                "hash fail".to_string(),
            )
        }
    };
    let pool2 = s.pool.clone();
    let h2 = auth::token::hash_token(&f.token);
    let wrote = db::write(&pool2, move |c| {
        // One transaction: a crash between statements must not leave a
        // half-applied reset (new password + reusable token).
        let tx = c.savepoint()?;
        db::users::update_password(&tx, uid, &hash)?;
        db::resets::mark_reset_used(&tx, &h2)?;
        db::sessions::delete_user(&tx, uid)?;
        tx.commit()?;
        Ok::<_, rusqlite::Error>(())
    })
    .await;
    if wrote.is_err() {
        return resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            headers,
            "reset failed".to_string(),
        );
    }
    mw::flash::set_flash(&mut headers, "success", "Password updated, please log in.");
    redirect("/login", headers)
}

// --- email verification ---
async fn verify(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    q: web::types::Query<HashMap<String, String>>,
) -> Resp {
    let q = q.into_inner();
    let ctx = Ctx::from_request(&req);
    let mut headers = HeaderMap::new();
    if !s.cfg.require_email_verification {
        return redirect("/login", headers);
    }
    let raw = q.get("token").cloned().unwrap_or_default();
    let bad = |_req: &HttpRequest| {
        let b = templates::s(templates::VerifyT {
            err: "link expired or already used — request a new one below".into(),
            csrf: ctx.csrf.clone(),
            sent: false,
        });
        resp(StatusCode::OK, HeaderMap::new(), b)
    };
    if raw.is_empty() {
        let b = templates::s(templates::VerifyT {
            err: "missing token".into(),
            csrf: ctx.csrf.clone(),
            sent: false,
        });
        return resp(StatusCode::OK, headers, b);
    }
    let _pool = s.pool.clone();
    let h = auth::token::hash_token(&raw);
    let hq = h.clone();
    let row =
        s.read(move |c| db::verifications::get_verification(c, &hq).map_err(|e| e.to_string()));
    let uid = match db::resets::valid(row.unwrap_or(None)) {
        Some(uid) => uid,
        None => return bad(&req),
    };
    let pool2 = s.pool.clone();
    let h2 = h.clone();
    let wrote = db::write(&pool2, move |c| {
        let tx = c.savepoint()?;
        db::users::mark_verified(&tx, uid)?;
        db::verifications::mark_verification_used(&tx, &h2)?;
        tx.commit()?;
        Ok::<_, rusqlite::Error>(())
    })
    .await;
    if wrote.is_err() {
        return resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            headers,
            "verification failed".to_string(),
        );
    }
    mw::flash::set_flash(&mut headers, "success", "Email verified, please log in.");
    redirect("/login", headers)
}

async fn verify_resend_page(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    if !s.cfg.require_email_verification {
        return redirect("/register", HeaderMap::new());
    }
    if logged_in(&ctx) {
        return redirect("/", HeaderMap::new());
    }
    html(templates::s(templates::VerifyT {
        err: String::new(),
        csrf: ctx.csrf.clone(),
        sent: false,
    }))
}

async fn verify_resend_post(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    f: web::types::Form<ForgotForm>,
) -> Resp {
    let ctx = Ctx::from_request(&req);
    let f = f.into_inner();
    let headers = HeaderMap::new();
    if !s.cfg.require_email_verification {
        return redirect("/", headers);
    }
    if !crate::validate::required(&f.email) || !crate::validate::is_email(&f.email) {
        let b = templates::s(templates::VerifyT {
            err: "email invalid".into(),
            csrf: ctx.csrf.clone(),
            sent: false,
        });
        return resp(StatusCode::OK, headers, b);
    }
    let _pool = s.pool.clone();
    let email = f.email.clone();
    if let Ok(Some(u)) = s.read(move |c| db::users::by_email(c, &email).map_err(|e| e.to_string()))
    {
        if !u.verified {
            let (raw, hash_tok) = auth::token::new_token();
            let uid = u.id;
            let pool2 = s.pool.clone();
            let wrote = db::write(&pool2, move |c| {
                db::verifications::create_verification(c, &hash_tok, uid)
            })
            .await;
            if wrote.is_err() {
                return resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    HeaderMap::new(),
                    "request failed".to_string(),
                );
            }
            let link = format!("{}/verify?token={raw}", s.cfg.base_url);
            let html = format!("<p>Click the link below to verify your email (valid for 24 hours):</p><p><a href=\"{link}\">{link}</a></p>");
            crate::jobs::send_mail(
                &s.pool,
                &s.mail,
                &f.email,
                "Verify your SlugPost account",
                &html,
                &link,
            )
            .await;
        }
    }
    let b = templates::s(templates::VerifyT {
        err: String::new(),
        csrf: ctx.csrf.clone(),
        sent: true,
    });
    resp(StatusCode::OK, headers, b)
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use super::*;
    use crate::handler::testsupport::TestApp;
    use crate::handler::Shared;
    use ntex::web::test;
    use std::collections::HashMap;
    use std::sync::Arc;

    struct Jar(HashMap<String, String>);

    impl Jar {
        fn cookies(&self) -> String {
            self.0
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ")
        }
        fn store(&mut self, headers: &HeaderMap) {
            for v in headers.get_all(header::SET_COOKIE) {
                if let Ok(s) = v.to_str() {
                    let kv = s.split(';').next().unwrap_or("");
                    if let Some((k, val)) = kv.split_once('=') {
                        if s.contains("Max-Age=0") {
                            self.0.remove(k);
                        } else {
                            self.0.insert(k.to_string(), val.to_string());
                        }
                    }
                }
            }
        }
    }

    async fn req(
        app: &TestApp,
        method: &str,
        uri: &str,
        jar: &mut Jar,
        form: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut b = match method {
            "POST" => test::TestRequest::post(),
            "PUT" => test::TestRequest::put(),
            "DELETE" => test::TestRequest::delete(),
            _ => test::TestRequest::get(),
        }
        .uri(uri);
        if !jar.0.is_empty() {
            b = b.header(header::COOKIE, jar.cookies());
        }
        if let Some(f) = form {
            b = b
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .payload(f.to_string());
        }
        let resp = test::call_service(app, b.to_request()).await;
        let status = resp.status();
        let headers = resp.headers().clone();
        jar.store(&headers);
        let bytes = test::read_body(resp).await;
        (status, headers, String::from_utf8_lossy(&bytes).to_string())
    }

    async fn test_app(verify: bool) -> (TestApp, Shared, tempfile::TempDir) {
        let (state, tmp) = Shared::test_with(verify);
        let worker = WorkerState::new(Arc::new(state.clone()));
        let app = test::init_service_st(worker, super::super::app(state.clone())).await;
        (app, state, tmp)
    }

    #[ntex::test]
    async fn auth_flow() {
        let (app, state, _tmp) = test_app(true).await;
        let mut jar = Jar(HashMap::new());
        // register -> unverified
        let (s, h, _) = req(
            &app,
            "POST",
            "/register",
            &mut jar,
            Some("email=a%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/login");
        // login blocked before verification
        let (s, _, b) = req(
            &app,
            "POST",
            "/login",
            &mut jar,
            Some("email=a%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("verify your email"), "{b}");
        // verify -> login ok (self-made token + direct insert)
        let (raw2, hash2) = crate::auth::token::new_token();
        let pool = state.pool.clone();
        db::write(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='a@t.id'", [], |r| {
                r.get(0)
            })?;
            crate::db::resets::create_verification(c, &hash2, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _, _) = req(
            &app,
            "GET",
            &format!("/verify?token={raw2}"),
            &mut jar,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, h, _) = req(
            &app,
            "POST",
            "/login",
            &mut jar,
            Some("email=a%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/");
        // wrong password
        let (s, _, b) = req(
            &app,
            "POST",
            "/login",
            &mut Jar(HashMap::new()),
            Some("email=a%40t.id&password=wrongpass"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("wrong email"), "{b}");
        // forgot always succeeds (including unknown emails)
        let (s, _, _) = req(
            &app,
            "POST",
            "/forgot",
            &mut jar,
            Some("email=ghost%40t.id"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        // reset invalid
        let (s, _, b) = req(
            &app,
            "POST",
            "/reset",
            &mut jar,
            Some("token=nope&password=newpass456"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("expired"), "{b}");
        // valid reset -> login with the new password
        let (raw3, hash3) = crate::auth::token::new_token();
        let pool = state.pool.clone();
        db::write(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='a@t.id'", [], |r| {
                r.get(0)
            })?;
            crate::db::resets::create_reset(c, &hash3, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _, _) = req(
            &app,
            "POST",
            "/reset",
            &mut jar,
            Some(&format!("token={raw3}&password=newpass123")),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, _, _) = req(
            &app,
            "POST",
            "/login",
            &mut Jar(HashMap::new()),
            Some("email=a%40t.id&password=newpass123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        // validation: rejected with a 200 re-render (Google-only UI shows no per-field errors).
        let (s, _, b) = req(
            &app,
            "POST",
            "/register",
            &mut Jar(HashMap::new()),
            Some("email=&password=short"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("Create account"), "{b}");
        // logout without a cookie still 303
        let (s, _, _) = req(&app, "POST", "/logout", &mut Jar(HashMap::new()), None).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        // verify without a token
        let (s, _, b) = req(&app, "GET", "/verify", &mut Jar(HashMap::new()), None).await;
        assert!(s == StatusCode::OK && b.contains("missing token"), "{b}");
    }

    #[ntex::test]
    async fn verify_disabled_auto_login() {
        let (app, _state, _tmp) = test_app(false).await;
        let mut jar = Jar(HashMap::new());
        let (s, h, _) = req(
            &app,
            "POST",
            "/register",
            &mut jar,
            Some("email=p%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/");
        assert!(jar.0.contains_key("slugpost_session"));
        let (s, _, _) = req(
            &app,
            "GET",
            "/verify?token=x",
            &mut Jar(HashMap::new()),
            None,
        )
        .await;
        assert!(s == StatusCode::SEE_OTHER || s == StatusCode::FOUND);
    }

    #[ntex::test]
    async fn prod_csrf() {
        let (mut state, _tmp) = Shared::test_with(true);
        let _keep = _tmp;
        state.cfg = std::sync::Arc::new(crate::config::Config {
            env: "prod".into(),
            email_driver: "resend".into(),
            ..(*state.cfg).clone()
        });
        let app = testsupport::build_test_app(state).await;
        // without a token -> 400
        let (s, _, _) = req(
            &app,
            "POST",
            "/login",
            &mut Jar(HashMap::new()),
            Some("email=a@b.c&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[ntex::test]
    async fn prod_csrf_header_token() {
        let (mut state, _tmp) = Shared::test_with(true);
        let _keep = _tmp;
        state.cfg = std::sync::Arc::new(crate::config::Config {
            env: "prod".into(),
            email_driver: "resend".into(),
            ..(*state.cfg).clone()
        });
        let mut t = testsupport::T::anon(&state).await;
        // mint the csrf cookie
        let (_, h, _) = t.get_full("/login").await;
        let tok = h
            .get_all(header::SET_COOKIE)
            .find_map(|v| {
                v.to_str()
                    .ok()?
                    .strip_prefix("slugpost_csrf=")?
                    .split(';')
                    .next()
                    .map(str::to_string)
            })
            .expect("csrf cookie must be set");
        // header token (what app.js sends for bare hx-post) passes CSRF;
        // wrong password then re-renders login (200), not 400
        let (s, _, _) = t
            .request_with(
                "POST",
                "/login",
                Some((
                    "application/x-www-form-urlencoded",
                    b"email=a%40b.c&password=password123",
                )),
                &[("x-csrf-token", tok)],
            )
            .await;
        assert_eq!(s, StatusCode::OK);
    }

    #[ntex::test]
    async fn secure_cookie_follows_scheme() {
        use crate::config::Config;
        let mut h = HeaderMap::new();
        let dev = Config {
            env: "dev".into(),
            ..Config::load()
        };
        let mut rh = HeaderMap::new();
        let exp = now_secs() + 3600;
        set_session(&mut h, "raw", exp, &dev, &rh);
        assert!(!h
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("Secure"));
        let prod = Config {
            env: "prod".into(),
            ..Config::load()
        };
        let mut h2 = HeaderMap::new();
        set_session(&mut h2, "raw", exp, &prod, &rh);
        assert!(!h2
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("Secure"));
        rh.insert(
            ntex::http::header::HeaderName::from_static("x-forwarded-proto"),
            "https".parse().unwrap(),
        );
        let mut h3 = HeaderMap::new();
        set_session(&mut h3, "raw", exp, &prod, &rh);
        assert!(h3
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("Secure"));
    }

    async fn register_verify_login(
        app: &TestApp,
        state: &Shared,
        jar: &mut Jar,
        email: &str,
        tag: &str,
    ) {
        let form = format!("email={email}&password=password123");
        let (s, _, _) = req(app, "POST", "/register", jar, Some(&form)).await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{tag}");
        let (raw, hash) = crate::auth::token::new_token();
        let pool = state.pool.clone();
        let lookup = email.replace("%40", "@");
        db::write(&pool, move |c| {
            let uid: i64 =
                c.query_row("SELECT id FROM users WHERE email=?", [lookup], |r| r.get(0))?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _, _) = req(app, "GET", &format!("/verify?token={raw}"), jar, None).await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{tag}");
        let (s, _, _) = req(app, "POST", "/login", jar, Some(&form)).await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{tag}");
    }

    #[ntex::test]
    async fn pages_anon() {
        let (app, _state, _tmp) = test_app(true).await;
        let mut jar = Jar(HashMap::new());
        for (uri, needle) in [
            ("/register", "Create account"),
            ("/login", "Sign in"),
            ("/forgot", "Reset password"),
            ("/reset?token=abc123", "abc123"),
            ("/verify-resend", "Verify email"),
        ] {
            let (s, _, b) = req(&app, "GET", uri, &mut jar, None).await;
            assert!(s == StatusCode::OK && b.contains(needle), "{uri}: {b}");
        }
    }

    #[ntex::test]
    async fn pages_redirect_when_logged_in() {
        let (app, state, _tmp) = test_app(true).await;
        let mut jar = Jar(HashMap::new());
        register_verify_login(&app, &state, &mut jar, "logged%40t.id", "setup").await;
        for uri in ["/register", "/login", "/forgot", "/verify-resend"] {
            let (s, h, _) = req(&app, "GET", uri, &mut jar, None).await;
            assert_eq!(s, StatusCode::SEE_OTHER, "{uri}");
            assert_eq!(h.get(header::LOCATION).unwrap(), "/", "{uri}");
        }
    }

    #[ntex::test]
    async fn register_validation_and_taken() {
        let (app, _state, _tmp) = test_app(true).await;
        // Invalid shapes re-render the standalone page (200, no session).
        let (s, _, b) = req(
            &app,
            "POST",
            "/register",
            &mut Jar(HashMap::new()),
            Some("email=&password=password123"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("Create account"), "{b}");
        let (s, _, b) = req(
            &app,
            "POST",
            "/register",
            &mut Jar(HashMap::new()),
            Some("email=v%40t.id&password=short"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("Create account"), "{b}");
        let (s, _, _) = req(
            &app,
            "POST",
            "/register",
            &mut Jar(HashMap::new()),
            Some("email=dup%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, _, b) = req(
            &app,
            "POST",
            "/register",
            &mut Jar(HashMap::new()),
            Some("email=dup%40t.id&password=password123"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("Create account"), "{b}");
    }

    #[ntex::test]
    async fn display_name_shown_or_email_fallback() {
        let (app, state, _tmp) = test_app(true).await;
        // with name: nav shows the name
        let mut jar = Jar(HashMap::new());
        let form = "email=named%40t.id&password=password123&name=Ada+Lovelace";
        let (s, _, _) = req(&app, "POST", "/register", &mut jar, Some(form)).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (raw, hash) = crate::auth::token::new_token();
        let pool = state.pool.clone();
        db::write(&pool, move |c| {
            let uid: i64 =
                c.query_row("SELECT id FROM users WHERE email=?", ["named@t.id"], |r| {
                    r.get(0)
                })?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _, _) = req(&app, "GET", &format!("/verify?token={raw}"), &mut jar, None).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, _, _) = req(
            &app,
            "POST",
            "/login",
            &mut jar,
            Some("email=named%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, _, b) = req(&app, "GET", "/publish", &mut jar, None).await;
        assert!(s == StatusCode::OK && b.contains("Ada Lovelace"), "{b}");
        // without name: nav falls back to email
        let mut jar2 = Jar(HashMap::new());
        register_verify_login(&app, &state, &mut jar2, "plain%40t.id", "plain").await;
        let (s, _, b) = req(&app, "GET", "/publish", &mut jar2, None).await;
        assert!(s == StatusCode::OK && b.contains("plain@t.id"), "{b}");
    }

    #[ntex::test]
    async fn logout_clears_session() {
        let (app, state, _tmp) = test_app(true).await;
        let mut jar = Jar(HashMap::new());
        register_verify_login(&app, &state, &mut jar, "lo%40t.id", "setup").await;
        assert!(jar.0.contains_key("slugpost_session"));
        let (s, h, _) = req(&app, "POST", "/logout", &mut jar, None).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/");
        assert!(!jar.0.contains_key("slugpost_session"));
        // session is gone server-side: protected pages bounce to login
        let (s, h, _) = req(&app, "GET", "/admin", &mut jar, None).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/login");
    }

    #[ntex::test]
    async fn forgot_known_and_unknown() {
        let (app, _state, _tmp) = test_app(true).await;
        let mut setup = Jar(HashMap::new());
        let (s, _, _) = req(
            &app,
            "POST",
            "/register",
            &mut setup,
            Some("email=k%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, _, b) = req(
            &app,
            "POST",
            "/forgot",
            &mut Jar(HashMap::new()),
            Some("email=k%40t.id"),
        )
        .await;
        assert!(
            s == StatusCode::OK && b.contains("reset link is on its way"),
            "{b}"
        );
        let (s, _, b) = req(
            &app,
            "POST",
            "/forgot",
            &mut Jar(HashMap::new()),
            Some("email=nobody%40t.id"),
        )
        .await;
        assert!(
            s == StatusCode::OK && b.contains("reset link is on its way"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn reset_post_validation() {
        let (app, state, _tmp) = test_app(true).await;
        let (s, _, b) = req(
            &app,
            "POST",
            "/reset",
            &mut Jar(HashMap::new()),
            Some("token=&password=newpass123"),
        )
        .await;
        assert!(
            s == StatusCode::OK && b.contains("invalid token/password"),
            "{b}"
        );
        // short password is rejected even with an otherwise valid token
        let mut setup = Jar(HashMap::new());
        let (s, _, _) = req(
            &app,
            "POST",
            "/register",
            &mut setup,
            Some("email=rp%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (raw, hash) = crate::auth::token::new_token();
        let pool = state.pool.clone();
        db::write(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='rp@t.id'", [], |r| {
                r.get(0)
            })?;
            crate::db::resets::create_reset(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _, b) = req(
            &app,
            "POST",
            "/reset",
            &mut Jar(HashMap::new()),
            Some(&format!("token={raw}&password=short")),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("password min 8"), "{b}");
    }

    #[ntex::test]
    async fn verify_expired_and_bogus() {
        let (app, state, _tmp) = test_app(true).await;
        let mut setup = Jar(HashMap::new());
        let (s, _, _) = req(
            &app,
            "POST",
            "/register",
            &mut setup,
            Some("email=x%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (raw, hash) = crate::auth::token::new_token();
        let pool = state.pool.clone();
        db::write(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='x@t.id'", [], |r| {
                r.get(0)
            })?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let h = crate::auth::token::hash_token(&raw);
        let pool = state.pool.clone();
        db::write(&pool, move |c| {
            c.execute("UPDATE email_verifications SET expires_at=strftime('%s','now')-10 WHERE token_hash=?", [h])?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _, b) = req(
            &app,
            "GET",
            &format!("/verify?token={raw}"),
            &mut Jar(HashMap::new()),
            None,
        )
        .await;
        assert!(
            s == StatusCode::OK && b.contains("expired or already used"),
            "{b}"
        );
        let (s, _, b) = req(
            &app,
            "GET",
            "/verify?token=bogus",
            &mut Jar(HashMap::new()),
            None,
        )
        .await;
        assert!(
            s == StatusCode::OK && b.contains("expired or already used"),
            "{b}"
        );
    }

    #[ntex::test]
    async fn verify_success_sets_flash() {
        let (app, state, _tmp) = test_app(true).await;
        let mut setup = Jar(HashMap::new());
        let (s, _, _) = req(
            &app,
            "POST",
            "/register",
            &mut setup,
            Some("email=vf%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (raw, hash) = crate::auth::token::new_token();
        let pool = state.pool.clone();
        db::write(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='vf@t.id'", [], |r| {
                r.get(0)
            })?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, h, _) = req(
            &app,
            "GET",
            &format!("/verify?token={raw}"),
            &mut Jar(HashMap::new()),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/login");
        let flash = h
            .get_all(header::SET_COOKIE)
            .any(|v| v.to_str().unwrap().contains("slugpost_flash"));
        assert!(flash, "verify success must set a flash cookie");
    }

    #[ntex::test]
    async fn verify_resend_posts() {
        let (app, state, _tmp) = test_app(true).await;
        // unknown email: same sent page, no enumeration
        let (s, _, b) = req(
            &app,
            "POST",
            "/verify-resend",
            &mut Jar(HashMap::new()),
            Some("email=ghost%40t.id"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("on its way"), "{b}");
        // unverified user: resend renders the sent page
        let mut setup = Jar(HashMap::new());
        let (s, _, _) = req(
            &app,
            "POST",
            "/register",
            &mut setup,
            Some("email=u%40t.id&password=password123"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, _, b) = req(
            &app,
            "POST",
            "/verify-resend",
            &mut Jar(HashMap::new()),
            Some("email=u%40t.id"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("on its way"), "{b}");
        // already-verified user: same sent page, no error
        let (raw, hash) = crate::auth::token::new_token();
        let pool = state.pool.clone();
        db::write(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='u@t.id'", [], |r| {
                r.get(0)
            })?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _, _) = req(
            &app,
            "GET",
            &format!("/verify?token={raw}"),
            &mut Jar(HashMap::new()),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, _, b) = req(
            &app,
            "POST",
            "/verify-resend",
            &mut Jar(HashMap::new()),
            Some("email=u%40t.id"),
        )
        .await;
        assert!(s == StatusCode::OK && b.contains("on its way"), "{b}");
    }

    #[ntex::test]
    async fn verify_resend_disabled() {
        let (app, _state, _tmp) = test_app(false).await;
        let (s, h, _) = req(
            &app,
            "GET",
            "/verify-resend",
            &mut Jar(HashMap::new()),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/register");
        let (s, h, _) = req(
            &app,
            "POST",
            "/verify-resend",
            &mut Jar(HashMap::new()),
            Some("email=a%40t.id"),
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/");
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::super::testsupport;
    use ntex::http::StatusCode;

    async fn drop_table(t: &testsupport::T, sql: &str) {
        let pool = t.state.pool.clone();
        let sql = sql.to_string();
        crate::db::write(&pool, move |c| {
            c.execute_batch(&sql).map_err(|e| e.to_string())
        })
        .await
        .unwrap();
    }

    async fn make_reset_token(t: &testsupport::T, email: &str) -> String {
        let pool = t.state.pool.clone();
        let (raw, hash) = crate::auth::token::new_token();
        let email = email.to_string();
        crate::db::write(&pool, move |c| {
            let uid: i64 = c
                .query_row("SELECT id FROM users WHERE email=?", [&email], |r| r.get(0))
                .map_err(|e: rusqlite::Error| e.to_string())?;
            crate::db::resets::create_reset(c, &hash, uid).map_err(|e| e.to_string())
        })
        .await
        .unwrap();
        raw
    }

    async fn make_verify_token(t: &testsupport::T, email: &str) -> String {
        let pool = t.state.pool.clone();
        let (raw, hash) = crate::auth::token::new_token();
        let email = email.to_string();
        crate::db::write(&pool, move |c| {
            let uid: i64 = c
                .query_row("SELECT id FROM users WHERE email=?", [&email], |r| r.get(0))
                .map_err(|e: rusqlite::Error| e.to_string())?;
            crate::db::verifications::create_verification(c, &hash, uid).map_err(|e| e.to_string())
        })
        .await
        .unwrap();
        raw
    }

    #[ntex::test]
    async fn shape_errors_stay_per_field() {
        let mut t = testsupport::T::new(true).await;
        // login/register are Google-only pages: bad shapes re-render the
        // Sign in page (200, no session) instead of per-field errors.
        let (s, _, b) = t.post("/login", "email=bad&password=x").await;
        assert!(s == StatusCode::OK && b.contains("Sign in"), "{s} {b}");
        let (s, _, b) = t.post("/forgot", "email=bad").await;
        assert!(
            s == StatusCode::OK && b.contains("email invalid"),
            "{s} {b}"
        );
        let (s, _, b) = t.post("/verify-resend", "email=bad").await;
        assert!(
            s == StatusCode::OK && b.contains("email invalid"),
            "{s} {b}"
        );
    }

    #[ntex::test]
    async fn broken_table_500s() {
        // register sessions-create failure (no-verify instant login)
        let mut t = testsupport::T::new(false).await;
        drop_table(&t, "DROP TABLE sessions").await;
        let (s, _, _) = t
            .post("/register", "email=a%40t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);

        // register verification-create failure
        let mut t = testsupport::T::new(true).await;
        drop_table(&t, "DROP TABLE email_verifications").await;
        let (s, _, _) = t
            .post("/register", "email=b%40t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);

        // login sessions-create failure
        let mut t = testsupport::T::login("sessfail@t.id").await;
        drop_table(&t, "DROP TABLE sessions").await;
        let (s, _, _) = t
            .post("/login", "email=sessfail%40t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);

        // forgot create-reset failure
        let mut t = testsupport::T::login("rstfail@t.id").await;
        drop_table(&t, "DROP TABLE password_resets").await;
        let (s, _, _) = t.post("/forgot", "email=rstfail%40t.id").await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);

        // resend create-verification failure (unverified user)
        let mut t = testsupport::T::new(true).await;
        let (s, _, _) = t
            .post("/register", "email=rs%40t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        drop_table(&t, "DROP TABLE email_verifications").await;
        let (s, _, _) = t.post("/verify-resend", "email=rs%40t.id").await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[ntex::test]
    async fn trigger_abort_500s_and_rolls_back() {
        // reset: abort the UPDATE on users -> whole tx fails
        let mut t = testsupport::T::login("rstw@t.id").await;
        let raw = make_reset_token(&t, "rstw@t.id").await;
        drop_table(
            &t,
            "CREATE TRIGGER no_upd BEFORE UPDATE ON users BEGIN SELECT RAISE(ABORT, 'nope'); END",
        )
        .await;
        let (s, _, _) = t
            .post("/reset", &format!("token={raw}&password=newpassword123"))
            .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);

        // verify: abort the UPDATE on users -> whole tx fails
        let mut t = testsupport::T::new(true).await;
        let (s, _, _) = t
            .post("/register", "email=meu%40t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let raw = make_verify_token(&t, "meu@t.id").await;
        drop_table(
            &t,
            "CREATE TRIGGER no_vupd BEFORE UPDATE ON users BEGIN SELECT RAISE(ABORT, 'nope'); END",
        )
        .await;
        let (s, _) = t.get(&format!("/verify?token={raw}")).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    }
}

#[cfg(test)]
mod oauth_tests {
    use super::super::testsupport;
    use ntex::http::StatusCode;

    // Process env is global: every test touching GOOGLE_*_URL overrides
    // serializes on this async mutex and restores the env afterwards.
    // (tokio Mutex, not std: the guard is held across .await.)
    static OAUTH_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Minimal HTTP stub: one canned JSON response, then done.
    fn fake_json(status: u16, body: &'static str) -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        let ln = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", ln.local_addr().unwrap());
        std::thread::spawn(move || {
            let Ok((mut s, _)) = ln.accept() else { return };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            let mut line = String::new();
            loop {
                line.clear();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let t = line.trim().to_lowercase();
                if let Some(v) = t.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
                if line == "\r\n" {
                    break;
                }
            }
            if len > 0 {
                let mut buf = vec![0u8; len];
                let _ = r.read_exact(&mut buf);
            }
            let _ = s.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        });
        url
    }

    /// Point the OAuth endpoints at local stubs. Returns the env lock guard:
    /// hold it until the test ends, then clear the overrides.
    async fn stub_google(profile: &'static str) -> tokio::sync::MutexGuard<'static, ()> {
        let guard = OAUTH_ENV_LOCK.lock().await;
        std::env::set_var(
            "GOOGLE_TOKEN_URL",
            fake_json(200, r#"{"access_token":"mock-token"}"#),
        );
        std::env::set_var("GOOGLE_USERINFO_URL", fake_json(200, profile));
        guard
    }

    fn unstub_google() {
        std::env::remove_var("GOOGLE_TOKEN_URL");
        std::env::remove_var("GOOGLE_USERINFO_URL");
    }

    async fn enable_google(t: &mut testsupport::T) {
        let mut cfg = (*t.state.cfg).clone();
        cfg.google_client_id = "test-client-id".into();
        cfg.google_client_secret = "test-client-secret".into();
        t.state.cfg = std::sync::Arc::new(cfg);
        t.app = testsupport::build_test_app(t.state.clone()).await;
    }

    /// GET /auth/google (no redirects followed in T): the Location carries
    /// the Google auth URL + state, and the state cookie is set.
    async fn start_oauth(t: &mut testsupport::T) -> String {
        let (s, h, _) = t.get_full("/auth/google").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let loc = h
            .get(ntex::http::header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(loc.contains("accounts.google.com"), "{loc}");
        assert!(loc.contains("client_id=test-client-id"), "{loc}");
        let state = loc
            .split("state=")
            .nth(1)
            .unwrap_or("")
            .split('&')
            .next()
            .unwrap_or("")
            .to_string();
        assert!(!state.is_empty(), "{loc}");
        assert!(
            h.get_all(ntex::http::header::SET_COOKIE)
                .any(|v| v.to_str().unwrap().starts_with("oauth_state=")),
            "state cookie must be set"
        );
        state
    }

    #[ntex::test]
    async fn google_disabled() {
        let mut t = testsupport::T::new(true).await;
        let (s, _, b) = t.get_full("/auth/google").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(b.contains("not configured"), "{b}");
        // Google is the sole auth method (mirrors v2): the button is always
        // shown; an unconfigured server fails at the /auth/google route.
        for uri in ["/login", "/register"] {
            let (s, b) = t.get(uri).await;
            assert_eq!(s, StatusCode::OK);
            assert!(
                b.contains("/auth/google"),
                "{uri} must show the Google button"
            );
        }
    }

    #[ntex::test]
    async fn google_login_shows_button_and_redirects() {
        let mut t = testsupport::T::new(true).await;
        enable_google(&mut t).await;
        for uri in ["/login", "/register"] {
            let (s, b) = t.get(uri).await;
            assert_eq!(s, StatusCode::OK);
            assert!(
                b.contains("/auth/google"),
                "{uri} must show the Google button"
            );
        }
        start_oauth(&mut t).await;
    }

    #[ntex::test]
    async fn google_callback_state_mismatch() {
        let mut t = testsupport::T::new(true).await;
        enable_google(&mut t).await;
        let _state = start_oauth(&mut t).await;
        // Wrong state -> back to login with a flash, no session.
        let (s, _, _) = t
            .get_full("/auth/google/callback?code=x&state=tampered")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, b) = t.get("/login").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("Google sign-in failed"), "{b}");
        // Missing code likewise fails.
        let (s, _, _) = t.get_full("/auth/google/callback?state=only").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
    }

    #[ntex::test]
    async fn google_callback_success_creates_verified_user() {
        let _env =
            stub_google(r#"{"id":"g123","email":"GUser@Example.com","name":"G User"}"#).await;
        let mut t = testsupport::T::new(true).await;
        enable_google(&mut t).await;
        let state = start_oauth(&mut t).await;
        let (s, h, _) = t
            .get_full(&format!(
                "/auth/google/callback?code=authcode&state={state}"
            ))
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(ntex::http::header::LOCATION).unwrap(), "/");
        let (s, b) = t.get("/publish").await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("guser@example.com"), "{b}");
        // Verified + linked in the DB (email lowercased like dulak).
        let verified: i64 = testsupport::q(
            &t.state,
            "SELECT email_verified_at IS NOT NULL FROM users WHERE email='guser@example.com'",
        )
        .await;
        assert_eq!(verified, 1);
        let google_id: String = testsupport::q(
            &t.state,
            "SELECT COALESCE(google_id,'') FROM users WHERE email='guser@example.com'",
        )
        .await;
        assert_eq!(google_id, "g123");
        // OAuth-only users have no password: password login stays rejected.
        let mut t2 = testsupport::T::anon(&t.state).await;
        let (s, _, b) = t2
            .post("/login", "email=guser%40example.com&password=password123")
            .await;
        assert_eq!(s, StatusCode::OK);
        assert!(b.contains("wrong email or password"), "{b}");
        unstub_google();
    }

    #[ntex::test]
    async fn claim_next_survives_google_oauth() {
        let _env = stub_google(r#"{"id":"g9","email":"claimnext@t.id","name":"C"}"#).await;
        let mut t = testsupport::T::new(true).await;
        enable_google(&mut t).await;
        // Register page threads the return URL into the Google button.
        let (s, b) = t.get("/register?next=/my-posts").await;
        assert!(
            s == StatusCode::OK && b.contains("/auth/google?next=/my-posts"),
            "{b}"
        );
        let (s, b) = t.get("/login?next=/my-posts").await;
        assert!(
            s == StatusCode::OK && b.contains("/auth/google?next=/my-posts"),
            "{b}"
        );
        // OAuth start stores it in a short-lived cookie...
        let (s, h, _) = t.get_full("/auth/google?next=/my-posts").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert!(
            h.get_all(ntex::http::header::SET_COOKIE)
                .any(|v| v.to_str().unwrap().starts_with("oauth_next=/my-posts")),
            "{h:?}"
        );
        let loc = h
            .get(ntex::http::header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let state = loc
            .split("state=")
            .nth(1)
            .unwrap_or("")
            .split('&')
            .next()
            .unwrap_or("")
            .to_string();
        // ...and the callback lands back on it (user now logged in).
        let (s, h, _) = t
            .get_full(&format!(
                "/auth/google/callback?code=authcode&state={state}"
            ))
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(ntex::http::header::LOCATION).unwrap(), "/my-posts");
        // Evil destinations still fall back to /.
        let (s, h, _) = t.get_full("/auth/google?next=//evil").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert!(
            !h.get_all(ntex::http::header::SET_COOKIE)
                .any(|v| v.to_str().unwrap().starts_with("oauth_next=")),
            "{h:?}"
        );
        unstub_google();
    }

    #[ntex::test]
    async fn register_next_survives_verification() {
        // Verification required: the claim return URL must survive the
        // register -> verify -> login hop via /login?next=.
        let mut t = testsupport::T::new(true).await;
        let (s, h, _) = t
            .post(
                "/register",
                "email=nv%40t.id&password=password123&next=/my-posts",
            )
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(
            h.get(ntex::http::header::LOCATION).unwrap(),
            "/login?next=/my-posts"
        );
        let (s, b) = t.get("/login?next=/my-posts").await;
        assert!(
            s == StatusCode::OK && b.contains("/auth/google?next=/my-posts"),
            "{b}"
        );
        // No next: unchanged behavior.
        let (s, h, _) = t
            .post("/register", "email=nv2%40t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(ntex::http::header::LOCATION).unwrap(), "/login");
    }

    #[ntex::test]
    async fn google_repeat_login_no_duplicate() {
        let _env = stub_google(r#"{"id":"g1","email":"r@t.id","name":"R"}"#).await;
        let mut t = testsupport::T::new(true).await;
        enable_google(&mut t).await;
        for _ in 0..2 {
            let state = start_oauth(&mut t).await;
            let (s, _, _) = t
                .get_full(&format!("/auth/google/callback?code=c&state={state}"))
                .await;
            assert_eq!(s, StatusCode::SEE_OTHER);
        }
        let n: i64 =
            testsupport::q(&t.state, "SELECT COUNT(*) FROM users WHERE email='r@t.id'").await;
        assert_eq!(n, 1);
        unstub_google();
    }

    #[ntex::test]
    async fn google_links_by_email() {
        let _env = stub_google(r#"{"id":"g999","email":"link@t.id","name":"Link User"}"#).await;
        let mut t = testsupport::T::login("link@t.id").await;
        enable_google(&mut t).await;
        let state = start_oauth(&mut t).await;
        let (s, _, _) = t
            .get_full(&format!("/auth/google/callback?code=c&state={state}"))
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let google_id: String = testsupport::q(
            &t.state,
            "SELECT COALESCE(google_id,'') FROM users WHERE email='link@t.id'",
        )
        .await;
        assert_eq!(google_id, "g999");
        let n: i64 = testsupport::q(&t.state, "SELECT COUNT(*) FROM users").await;
        assert_eq!(n, 1);
        unstub_google();
    }

    #[ntex::test]
    async fn google_rejects_conflicting_link() {
        let _env = stub_google(r#"{"id":"g-new","email":"clash@t.id","name":"Clash"}"#).await;
        let mut t = testsupport::T::new(true).await;
        enable_google(&mut t).await;
        let pool = t.state.pool.clone();
        crate::db::write(&pool, |c| {
            c.execute(
                "INSERT INTO users(email, name, password_hash, google_id, email_verified_at) VALUES('clash@t.id','Clash','x','g-other',CURRENT_TIMESTAMP)",
                [],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let state = start_oauth(&mut t).await;
        let (s, h, _) = t
            .get_full(&format!("/auth/google/callback?code=c&state={state}"))
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(ntex::http::header::LOCATION).unwrap(), "/login");
        let google_id: String = testsupport::q(
            &t.state,
            "SELECT COALESCE(google_id,'') FROM users WHERE email='clash@t.id'",
        )
        .await;
        assert_eq!(google_id, "g-other");
        unstub_google();
    }

    #[test]
    fn google_auth_redirect_shape() {
        let cfg = crate::config::Config {
            google_client_id: "cid".into(),
            ..crate::config::Config::load()
        };
        let url = super::google_auth_redirect(&cfg, "s t+a&te=");
        assert!(
            url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"),
            "{url}"
        );
        assert!(url.contains("client_id=cid"), "{url}");
        assert!(url.contains("scope=openid%20email%20profile"), "{url}");
        assert!(url.contains("state=s%20t%2Ba%26te%3D"), "{url}");
        assert!(url.contains("prompt=select_account"), "{url}");
        assert_eq!(super::urlencoding("abc-_.~"), "abc-_.~");
    }
}
