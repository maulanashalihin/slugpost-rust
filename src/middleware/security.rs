use std::sync::LazyLock;

use axum::{
    extract::Request,
    http::{HeaderName, HeaderValue, header},
    middleware::Next,
    response::Response,
};

use crate::assets::hashed;

/// Parsed once: per-request `HeaderValue::from_str` on a ~300-char CSP
/// string showed up as pure overhead in benchmarks. Values unchanged.
static FULL_HEADERS: LazyLock<Vec<(HeaderName, HeaderValue)>> = LazyLock::new(|| {
    vec![
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'self'; base-uri 'self'; object-src 'none'; frame-ancestors 'self'; img-src 'self' data: blob: https:; font-src 'self' data: https://fonts.gstatic.com; style-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net https://fonts.googleapis.com; script-src 'self' https://cdn.jsdelivr.net https://unpkg.com https://static.cloudflareinsights.com 'unsafe-eval'; connect-src 'self' https://cdn.jsdelivr.net https://cloudflareinsights.com; form-action 'self'"),
        ),
        (HeaderName::from_static("x-content-type-options"), HeaderValue::from_static("nosniff")),
        (header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN")),
        (
            header::REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        ),
        (
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
        ),
    ]
});

/// Editor-page CSP: the HTML/Markdown editors render a live preview of
/// author-supplied HTML in a sandboxed srcdoc iframe, and a srcdoc
/// document inherits its parent page's CSP. Author HTML commonly loads
/// the Tailwind Play CDN plus inline config/handlers — the same content
/// the public post view serves under `x-skip-csp` below — so the editor
/// routes (`/{slug}/edit/{token}`) additionally allow that CDN and
/// inline scripts. Scoped to those token-gated routes only; every other
/// page keeps FULL_HEADERS. The preview iframe stays
/// `sandbox="allow-scripts"` (opaque origin), so preview scripts still
/// cannot reach the editor chrome or cookies.
static EDITOR_HEADERS: LazyLock<Vec<(HeaderName, HeaderValue)>> = LazyLock::new(|| {
    let mut headers = FULL_HEADERS.clone();
    for (k, v) in headers.iter_mut() {
        if *k == header::CONTENT_SECURITY_POLICY {
            *v = HeaderValue::from_static("default-src 'self'; base-uri 'self'; object-src 'none'; frame-ancestors 'self'; img-src 'self' data: blob: https:; font-src 'self' data: https://fonts.gstatic.com; style-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net https://fonts.googleapis.com; script-src 'self' https://cdn.tailwindcss.com https://cdn.jsdelivr.net https://unpkg.com https://static.cloudflareinsights.com 'unsafe-eval' 'unsafe-inline'; connect-src 'self' https://cdn.jsdelivr.net https://cloudflareinsights.com; form-action 'self'");
        }
    }
    headers
});

/// `/{slug}/edit/{token}` — the only routes that embed a user-HTML preview.
fn is_editor_path(path: &str) -> bool {
    let mut it = path.split('/').filter(|s| !s.is_empty());
    matches!((it.next(), it.next(), it.next(), it.next()), (Some(_), Some("edit"), Some(_), None))
}

/// Machine endpoints (/healthz, /static, security.txt) never render HTML,
/// so the document-oriented headers (CSP, referrer, permissions) have no
/// consumer there. Keep only the transport-level ones.
static MINIMAL_HEADERS: LazyLock<Vec<(HeaderName, HeaderValue)>> = LazyLock::new(|| {
    vec![
        (HeaderName::from_static("x-content-type-options"), HeaderValue::from_static("nosniff")),
        (header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN")),
    ]
});

/// Standard security headers (mirrors slugpost middleware/security.go).
/// unsafe-eval is REQUIRED for hx-on:* + Alpine (expression compilation).
/// Cache-Control: all pages using this stack render user-specific content
/// and CSRF forms, so shared caches must not store them and the browser
/// must not serve stale copies (a cached form carries a dead CSRF token).
///
/// Raw-HTML post escape hatch: a handler may set `x-skip-csp: 1` (removed
/// here) to serve author-supplied HTML byte-identical to v2, which sends
/// no CSP at all for that content type. Only the post view uses it.
/// (Editor pages used to need inline import-map hashes here; the editors
/// are now esbuild bundles with vendored npm deps, so no hashes remain.)
pub async fn security(req: Request, next: Next) -> Response {
    // A shared-cacheable anonymous response must carry no Set-Cookie, or
    // the edge refuses to store it (BYPASS). The csrf middleware mints
    // `slugpost_csrf` for every cookieless visitor — but on a page the
    // handler marked `public` there is no anonymous POST surface (login /
    // register / password-gate pages all stay `no-store` and mint their
    // own), so the just-minted cookie is dead weight here: strip it.
    // Only the freshly-minted one can exist (the middleware never echoes
    // a cookie the client already sent), so dropping it is safe.
    let cookieless = crate::cookies::get(req.headers(), crate::middleware::csrf::CSRF_COOKIE).is_none();
    let editor_page = is_editor_path(req.uri().path());
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    let shared = h
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("public"));
    if shared && cookieless {
        let kept: Vec<_> = h
            .get_all(header::SET_COOKIE)
            .iter()
            .filter(|v| {
                v.to_str().ok().is_none_or(|s| {
                    !s.starts_with(&format!("{}=", crate::middleware::csrf::CSRF_COOKIE))
                })
            })
            .cloned()
            .collect();
        h.remove(header::SET_COOKIE);
        for v in kept {
            h.append(header::SET_COOKIE, v);
        }
    }
    let raw = h.remove("x-skip-csp").is_some();
    let headers = if editor_page { &EDITOR_HEADERS } else { &FULL_HEADERS };
    for (k, v) in headers.iter() {
        if raw && *k == header::CONTENT_SECURITY_POLICY {
            continue;
        }
        h.insert(k, v.clone());
    }
    // Default only: route-specific caching (e.g. immutable static assets)
    // wins when already set further down the stack.
    h.entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("private, no-store"));
    resp
}

/// Minimal headers for machine endpoints: no HTML rendered, no forms,
/// no session — CSP/referrer/permissions would be dead bytes.
pub async fn security_minimal(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    for (k, v) in MINIMAL_HEADERS.iter() {
        h.insert(k, v.clone());
    }
    resp
}

/// CachePublic: `/public/*` brand assets (favicons, icon, og-image) use
/// plain unhashed filenames, so `immutable` would risk stale-forever on
/// rename-free updates. A bounded 1-day `max-age` still lets browsers and
/// Cloudflare cache (HIT) with at most a day of staleness. Handler-set
/// Cache-Control wins when already present.
pub async fn cache_public(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("public, max-age=86400"));
    resp
}

/// CacheStatic: hashed files (app.<hash>.css) -> immutable for 1 year.
/// Without a manifest (dev) -> no-store.
pub async fn cache_static(req: Request, next: Next) -> Response {
    let immutable = hashed(req.uri().path());
    let mut resp = next.run(req).await;
    // or_insert: a handler-set value (e.g. no-store on a 404 miss) always
    // wins over the URL-hash guess.
    resp.headers_mut().entry(header::CACHE_CONTROL).or_insert(
        if immutable { "public, max-age=31536000, immutable" } else { "no-store" }.parse().unwrap(),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use tower::ServiceExt;

    #[tokio::test]
    async fn headers_and_cache() {
        async fn ok() -> &'static str {
            "x"
        }
        let app = Router::new().route("/s/app.abc12345.css", get(ok)).route("/s/app.css", get(ok)).layer(axum::middleware::from_fn(cache_static)).layer(axum::middleware::from_fn(security));
        let r = app.clone().oneshot(Request::builder().uri("/s/app.abc12345.css").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        let csp = r.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("script-src"));
        // Cloudflare Web Analytics beacon (auto-injected at the edge).
        assert!(csp.contains("https://static.cloudflareinsights.com"), "{csp}");
        assert!(csp.contains("https://cloudflareinsights.com"), "{csp}");
        assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, immutable");
        let r = app.oneshot(Request::builder().uri("/s/app.css").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(r.headers()["cache-control"], "no-store");
    }

    #[tokio::test]
    async fn editor_routes_get_preview_csp() {
        async fn ok() -> &'static str {
            "x"
        }
        let app = Router::new()
            .route("/bakso3/edit/tok123", get(ok))
            .route("/login", get(ok))
            .layer(axum::middleware::from_fn(security));
        // Editor preview (srcdoc iframe) inherits this policy: author
        // HTML needs the Tailwind CDN + inline scripts to look like the
        // public page.
        let r = app
            .clone()
            .oneshot(Request::builder().uri("/bakso3/edit/tok123").body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let csp = r.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("https://cdn.tailwindcss.com"), "{csp}");
        assert!(csp.contains("'unsafe-inline'"), "{csp}");
        // Everywhere else the tighter policy stands.
        let r = app
            .oneshot(Request::builder().uri("/login").body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let csp = r.headers()["content-security-policy"].to_str().unwrap();
        assert!(!csp.contains("cdn.tailwindcss.com"), "{csp}");
        assert!(super::is_editor_path("/bakso3/edit/tok123"));
        assert!(!super::is_editor_path("/bakso3"));
        assert!(!super::is_editor_path("/bakso3/edit"));
        assert!(!super::is_editor_path("/elementor"));
    }

    #[tokio::test]
    async fn public_brand_assets_are_shared_cached() {
        // /public/* filenames carry no content hash, so they get a bounded
        // 1-day max-age (browser + Cloudflare HIT) instead of immutable.
        async fn ok() -> &'static str {
            "x"
        }
        let app = Router::new().route("/public/icon.png", get(ok)).layer(axum::middleware::from_fn(cache_public));
        let r = app.oneshot(Request::builder().uri("/public/icon.png").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(r.headers()["cache-control"], "public, max-age=86400");
    }
}
