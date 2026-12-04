//! Custom-domain gate (port of v2 `middlewares/custom_domain.go`).
//! First middleware in the chain: requests whose Host is the main app
//! pass through untouched. Verified custom domains get a [`CustomDomain`]
//! extension (homepage rewrite at `/`, whitelist, 301 everything else to
//! the main app). Unknown hosts get 404 (no duplicate-content surface).

use axum::{
    extract::{Request, State},
    http::{StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::{db, handler::AppState};

/// Verified custom domain attached to the request by [`gate`].
#[derive(Clone, Debug)]
pub struct CustomDomain {
    pub host: String,
    // user_id + homepage_slug feed Fase 4 (SEO scoping) and audit flows.
    #[allow(dead_code)]
    pub user_id: i64,
    #[allow(dead_code)]
    pub homepage_slug: String,
}

/// Pending-verification domain (well-known probe in flight).
#[derive(Clone, Debug)]
pub struct PendingDomain {
    pub host: String,
}

/// Single-segment paths that are NOT post slugs on a custom domain —
/// redirected 301 to the main app (mirrors v2 `reservedSlugSet` plus our
/// own auth/static routes; /terms + /privacy stay slug-like like v2).
fn is_reserved(seg: &str) -> bool {
    matches!(
        seg,
        "docs"
            | "about"
            | "login"
            | "register"
            | "logout"
            | "forgot"
            | "forgot-password"
            | "reset"
            | "verify"
            | "verify-resend"
            | "publish"
            | "success"
            | "my-posts"
            | "assets"
            | "setting"
            | "domains"
            | "app"
            | "admin"
            | "api"
            | "auth"
            | "claim"
    )
}

fn allowed_prefix(path: &str) -> bool {
    ["/static/", "/public/", "/media/", "/dist/", "/assets/", "/storage/", "/.well-known/slugpost-verify/"]
        .iter()
        .any(|p| path.starts_with(p))
}

fn allowed_exact(path: &str) -> bool {
    matches!(path, "/sitemap.xml" | "/rss.xml" | "/robots.txt" | "/favicon.ico" | "/og-image.webp")
}

/// Main-app hostnames that bypass the gate: BASE_URL host + www variant +
/// loopback (mirrors v2 appHosts ["slugpost.com","www…","localhost"]).
pub fn app_hosts(base_url: &str) -> Vec<String> {
    let mut out = vec!["localhost".to_string(), "127.0.0.1".to_string(), "::1".to_string()];
    let bare = base_url
        .split("://")
        .nth(1)
        .unwrap_or(base_url)
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if !bare.is_empty() {
        if !out.contains(&bare) {
            out.push(bare.clone());
        }
        let www = format!("www.{bare}");
        if !bare.starts_with("www.") && !out.contains(&www) {
            out.push(www);
        }
    }
    out
}

fn host_header(req: &Request) -> Option<String> {
    req.headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| h.trim().to_lowercase())
        .filter(|h| !h.is_empty())
}

fn bare_host(full: &str) -> &str {
    match full.find(':') {
        Some(i) => &full[..i],
        None => full,
    }
}

pub async fn gate(State(s): State<AppState>, mut req: Request, next: Next) -> Response {
    let Some(full) = host_header(&req) else {
        // No Host (tests, direct-hyper): treat as main app.
        return next.run(req).await;
    };
    let bare = bare_host(&full).to_string();
    if app_hosts(&s.cfg.base_url).iter().any(|h| h == &bare) {
        return next.run(req).await;
    }

    let path = req.uri().path().to_string();

    // Pending verification: only the well-known endpoint may pass.
    if path.starts_with("/.well-known/slugpost-verify/") {
        let pool = s.pool.clone();
        let (f, b) = (full.clone(), bare.clone());
        let hit: Option<String> = db::blocking(&pool, move |c| {
            if db::domains::pending_by_host(c, &f)?.is_some() {
                return Ok::<_, rusqlite::Error>(Some(f.clone()));
            }
            if f != b && db::domains::pending_by_host(c, &b)?.is_some() {
                return Ok::<_, rusqlite::Error>(Some(b.clone()));
            }
            Ok(None)
        })
        .await
        .unwrap_or(None);
        if let Some(host) = hit {
            req.extensions_mut().insert(PendingDomain { host });
            return next.run(req).await;
        }
        // No pending record → fall through to the verified/404 path below.
    }

    // Verified domain (full host first, bare fallback — port is identity).
    let pool = s.pool.clone();
    let (f, b) = (full.clone(), bare.clone());
    let dom = db::blocking(&pool, move |c| {
        if let Some(d) = db::domains::by_host(c, &f)? {
            return Ok::<_, rusqlite::Error>(Some(d));
        }
        if f == b {
            return Ok(None);
        }
        db::domains::by_host(c, &b)
    })
    .await
    .unwrap_or(None);
    let Some(d) = dom else {
        return (StatusCode::NOT_FOUND, "Unknown domain").into_response();
    };

    req.extensions_mut().insert(CustomDomain {
        host: d.host.clone(),
        user_id: d.user_id,
        homepage_slug: d.homepage_slug.clone(),
    });

    // Domain root with a homepage set → rewrite to /<slug> so the
    // /:slug handler renders it (never the landing page).
    if path == "/" && !d.homepage_slug.is_empty() {
        let mut parts = req.uri().clone().into_parts();
        let pq = match req.uri().query() {
            Some(q) => format!("/{}?{q}", d.homepage_slug),
            None => format!("/{}", d.homepage_slug),
        };
        if let Ok(pq) = pq.parse() {
            parts.path_and_query = Some(pq);
            if let Ok(uri) = Uri::from_parts(parts) {
                *req.uri_mut() = uri;
                return next.run(req).await;
            }
        }
    }

    // Whitelist: read-only surface serves on the domain.
    let allowed = path == "/"
        || allowed_exact(&path)
        || allowed_prefix(&path)
        || (!path.trim_start_matches('/').contains('/')
            && !is_reserved(path.trim_start_matches('/')));
    if !allowed {
        let base = s.cfg.base_url.trim_end_matches('/');
        let dest = match req.uri().query() {
            Some(q) => format!("{base}{path}?{q}"),
            None => format!("{base}{path}"),
        };
        return (
            StatusCode::MOVED_PERMANENTLY,
            [(axum::http::header::LOCATION, dest)],
            String::new(),
        )
            .into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_hosts_covers_base_and_loopback() {
        let h = app_hosts("http://localhost:8081");
        assert!(h.contains(&"localhost".to_string()));
        assert!(h.contains(&"127.0.0.1".to_string()));
        let h = app_hosts("https://slugpost.com");
        assert!(h.contains(&"slugpost.com".to_string()));
        assert!(h.contains(&"www.slugpost.com".to_string()));
    }

    #[test]
    fn reserved_and_allowed_matrix() {
        assert!(is_reserved("login") && is_reserved("my-posts") && is_reserved("domains"));
        assert!(!is_reserved("terms") && !is_reserved("my-post"));
        assert!(allowed_exact("/sitemap.xml") && !allowed_exact("/healthz"));
        assert!(allowed_prefix("/media/x") && allowed_prefix("/static/a.css"));
        assert!(!allowed_prefix("/api/domains"));
    }
}
