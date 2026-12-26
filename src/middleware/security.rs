use std::sync::LazyLock;

use ntex::http::header;
use ntex::http::header::{HeaderName, HeaderValue};

use crate::assets::hashed;
use crate::cookies;
use crate::middleware::csrf::CSRF_COOKIE;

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
pub fn is_editor_path(path: &str) -> bool {
    let mut it = path.split('/').filter(|s| !s.is_empty());
    matches!(
        (it.next(), it.next(), it.next(), it.next()),
        (Some(_), Some("edit"), Some(_), None)
    )
}

/// Machine endpoints (/healthz, /static, security.txt) never render HTML,
/// so the document-oriented headers (CSP, referrer, permissions) have no
/// consumer there. Keep only the transport-level ones.
static MINIMAL_HEADERS: LazyLock<Vec<(HeaderName, HeaderValue)>> = LazyLock::new(|| {
    vec![
        (
            HeaderName::from_static("x-content-type-options"),
            HeaderValue::from_static("nosniff"),
        ),
        (
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        ),
    ]
});

/// Apply the full HTML security stack to a response (in place).
/// Standard security headers (mirrors slugpost middleware/security.go).
/// unsafe-eval is REQUIRED for hx-on:* + Alpine (expression compilation).
/// Cache-Control: all pages using this stack render user-specific content
/// and CSRF forms, so shared caches must not store them and the browser
/// must not serve stale copies (a cached form carries a dead CSRF token).
///
/// Raw-HTML post escape hatch: a handler may set `x-skip-csp: 1` (removed
/// here) to serve author-supplied HTML byte-identical to v2, which sends
/// no CSP at all for that content type. Only the post view uses it.
///
/// `cookieless`: the request arrived without a CSRF cookie. A shared-
/// cacheable response must carry no Set-Cookie, or the edge refuses to
/// store it (BYPASS); the just-minted csrf cookie is then stripped.
pub fn apply_full(h: &mut ntex::http::HeaderMap, path: &str, cookieless: bool) {
    let editor_page = is_editor_path(path);
    let shared = h
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("public"));
    if shared && cookieless {
        let kept: Vec<_> = h
            .get_all(header::SET_COOKIE)
            .filter(|v| {
                v.to_str()
                    .ok()
                    .is_none_or(|s| !s.starts_with(&format!("{CSRF_COOKIE}=")))
            })
            .cloned()
            .collect();
        h.remove(header::SET_COOKIE);
        for v in kept {
            h.append(header::SET_COOKIE, v);
        }
    }
    let raw = h.contains_key("x-skip-csp");
    if raw {
        h.remove("x-skip-csp");
    }
    let headers = if editor_page {
        &EDITOR_HEADERS
    } else {
        &FULL_HEADERS
    };
    for (k, v) in headers.iter() {
        if raw && *k == header::CONTENT_SECURITY_POLICY {
            continue;
        }
        h.insert(k.clone(), v.clone());
    }
    // Default only: route-specific caching (e.g. immutable static assets)
    // wins when already set further down the stack.
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
}

/// Minimal headers for machine endpoints: no HTML rendered, no forms,
/// no session — CSP/referrer/permissions would be dead bytes.
pub fn apply_minimal(h: &mut ntex::http::HeaderMap) {
    for (k, v) in MINIMAL_HEADERS.iter() {
        h.insert(k.clone(), v.clone());
    }
}

/// CachePublic: `/public/*` brand assets (favicons, icon, og-image) use
/// plain unhashed filenames, so `immutable` would risk stale-forever on
/// rename-free updates. A bounded 1-day `max-age` still lets browsers and
/// Cloudflare cache (HIT) with at most a day of staleness. Handler-set
/// Cache-Control wins when already present.
pub fn apply_cache_public(h: &mut ntex::http::HeaderMap) {
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=86400"),
        );
    }
}

/// CacheStatic: hashed files (app.<hash>.css) -> immutable for 1 year.
/// Without a manifest (dev) -> no-store. Handler-set value (e.g. no-store
/// on a 404 miss) always wins over the URL-hash guess.
pub fn apply_cache_static(h: &mut ntex::http::HeaderMap, path: &str) {
    let immutable = hashed(path);
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(if immutable {
                "public, max-age=31536000, immutable"
            } else {
                "no-store"
            }),
        );
    }
}

/// Cookieless check shared with the security middleware (CSRF cookie
/// absence on the REQUEST, captured before the response is produced).
pub fn cookieless(headers: &ntex::http::HeaderMap) -> bool {
    cookies::get(headers, CSRF_COOKIE).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ntex::web::HttpResponse;

    #[test]
    fn headers_and_cache() {
        let mut resp = HttpResponse::Ok().body("x");
        apply_cache_static(resp.headers_mut(), "/s/app.abc12345.css");
        apply_full(resp.headers_mut(), "/s/app.abc12345.css", false);
        let csp = resp
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("script-src"));
        assert!(
            csp.contains("https://static.cloudflareinsights.com"),
            "{csp}"
        );
        // Directive-scoped guard (mirrors the editor test): 'unsafe-eval'
        // must live under script-src itself, not merely exist somewhere
        // in the string (a stray token under style-src broke Alpine in
        // the ntex port and substring asserts waved it through).
        let script_src = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("script-src"))
            .expect("full CSP must carry a script-src directive");
        assert!(script_src.contains("'unsafe-eval'"), "{script_src}");
        assert!(csp.contains("https://cloudflareinsights.com"), "{csp}");
        assert_eq!(
            resp.headers().get("cache-control").unwrap(),
            "public, max-age=31536000, immutable"
        );

        let mut resp = HttpResponse::Ok().body("x");
        apply_cache_static(resp.headers_mut(), "/s/app.css");
        assert_eq!(resp.headers().get("cache-control").unwrap(), "no-store");
    }

    #[test]
    fn editor_routes_get_preview_csp() {
        let mut resp = HttpResponse::Ok().body("x");
        apply_full(resp.headers_mut(), "/bakso3/edit/tok123", false);
        let csp = resp
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("https://cdn.tailwindcss.com"), "{csp}");
        assert!(csp.contains("'unsafe-inline'"), "{csp}");
        // Regression guard (ntex port dropped it): script-src must exist
        // and carry 'unsafe-eval' itself — a stray token under style-src
        // does not satisfy Alpine's AsyncFunction compilation.
        let script_src = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("script-src"))
            .expect("editor CSP must carry a script-src directive");
        assert!(script_src.contains("'unsafe-eval'"), "{script_src}");
        assert!(script_src.contains("'unsafe-inline'"), "{script_src}");

        let mut resp = HttpResponse::Ok().body("x");
        apply_full(resp.headers_mut(), "/login", false);
        let csp = resp
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(!csp.contains("cdn.tailwindcss.com"), "{csp}");
        assert!(is_editor_path("/bakso3/edit/tok123"));
        assert!(!is_editor_path("/bakso3"));
        assert!(!is_editor_path("/bakso3/edit"));
        assert!(!is_editor_path("/elementor"));
    }

    #[test]
    fn public_brand_assets_are_shared_cached() {
        let mut resp = HttpResponse::Ok().body("x");
        apply_cache_public(resp.headers_mut());
        assert_eq!(
            resp.headers().get("cache-control").unwrap(),
            "public, max-age=86400"
        );

        // handler-set value wins
        let mut resp = HttpResponse::Ok()
            .header(header::CACHE_CONTROL, "public, max-age=5")
            .body("x");
        apply_cache_public(resp.headers_mut());
        assert_eq!(
            resp.headers().get("cache-control").unwrap(),
            "public, max-age=5"
        );
    }

    #[test]
    fn skip_csp_honored() {
        let mut resp = HttpResponse::Ok().header("x-skip-csp", "1").body("x");
        apply_full(resp.headers_mut(), "/some-post", false);
        assert!(resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .is_none());
        assert!(resp.headers().get("x-skip-csp").is_none());
    }
}
