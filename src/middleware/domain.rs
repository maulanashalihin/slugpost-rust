//! Custom-domain gate helpers (port of v2 `middlewares/custom_domain.go`).
//! The gate itself lives in `handler::load_ctx` (first filter): requests
//! whose Host is the main app pass through untouched. Verified custom
//! domains get a [`CustomDomain`] extension (homepage rewrite at `/`,
//! whitelist, 301 everything else to the main app). Unknown hosts get
//! 404 (no duplicate-content surface).

use ntex::http::HeaderMap;

/// Verified custom domain attached to the request by the gate filter.
#[derive(Clone, Debug)]
pub struct CustomDomain {
    pub host: String,
}

/// Pending-verification domain (well-known probe in flight).
#[derive(Clone, Debug)]
pub struct PendingDomain {
    pub host: String,
}

/// Single-segment paths that are NOT post slugs on a custom domain —
/// redirected 301 to the main app (mirrors v2 `reservedSlugSet` plus our
/// own auth/static routes; /terms + /privacy stay slug-like like v2).
pub(crate) fn is_reserved(seg: &str) -> bool {
    matches!(
        seg,
        "docs"
            | "about"
            | "elementor"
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

pub(crate) fn allowed_prefix(path: &str) -> bool {
    [
        "/static/",
        "/public/",
        "/media/",
        "/dist/",
        "/assets/",
        "/storage/",
        "/.well-known/slugpost-verify/",
    ]
    .iter()
    .any(|p| path.starts_with(p))
}

pub(crate) fn allowed_exact(path: &str) -> bool {
    matches!(
        path,
        "/sitemap.xml" | "/rss.xml" | "/robots.txt" | "/favicon.ico" | "/og-image.webp"
    )
}

/// Whether `path` may be served on a verified custom domain.
pub(crate) fn domain_allowed(path: &str) -> bool {
    path == "/"
        || allowed_exact(path)
        || allowed_prefix(path)
        || (!path.trim_start_matches('/').contains('/')
            && !is_reserved(path.trim_start_matches('/')))
}

/// Main-app hostnames that bypass the gate: BASE_URL host + www variant +
/// loopback (mirrors v2 appHosts ["slugpost.com","www…","localhost"]).
pub fn app_hosts(base_url: &str) -> Vec<String> {
    let mut out = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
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

pub fn host_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(ntex::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| h.trim().to_lowercase())
        .filter(|h| !h.is_empty())
}

pub fn bare_host(full: &str) -> &str {
    match full.find(':') {
        Some(i) => &full[..i],
        None => full,
    }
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
        assert!(domain_allowed("/") && domain_allowed("/some-post") && !domain_allowed("/login"));
    }
}
