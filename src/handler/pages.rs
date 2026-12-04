use axum::{
    Router,
    extract::State,
    http::{StatusCode, header},
    response::{Html, IntoResponse},
    routing::get,
};

use super::AppState;
use crate::templates;

/// Public essential pages (port of v2 `templates/*.templ` SSR pages:
/// about, terms, privacy, api docs). Self-contained HTML with inline CSS —
/// no shell, no JS dependency. Static routes take precedence over the
/// `/{slug}` catch-all in posts::routes, but this module is merged first
/// in the router anyway so the intent stays explicit.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/about", get(about))
        .route("/terms", get(terms))
        .route("/privacy", get(privacy))
        .route("/docs", get(docs))
        .route("/tos", get(tos))
}

/// "Last updated" line in the legal heroes (mirrors v2 main.go).
const LEGAL_UPDATED: &str = "July 26, 2026";

async fn about() -> impl IntoResponse {
    Html(templates::s(templates::AboutT))
}

async fn terms() -> impl IntoResponse {
    Html(templates::s(templates::TermsT { updated: LEGAL_UPDATED.into() }))
}

async fn privacy() -> impl IntoResponse {
    Html(templates::s(templates::PrivacyT { updated: LEGAL_UPDATED.into() }))
}

async fn docs(State(s): State<AppState>) -> impl IntoResponse {
    Html(templates::s(templates::DocsT { base_url: s.cfg.base_url.clone() }))
}

/// v2 kept /tos as a permanent redirect to /terms.
async fn tos() -> impl IntoResponse {
    (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, "/terms")], String::new())
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use axum::http::StatusCode;

    #[tokio::test]
    async fn essential_pages_render() {
        let mut t = testsupport::T::new(true);
        for (uri, needle) in [
            ("/about", "Why SlugPost exists"),
            ("/terms", "Terms of Service"),
            ("/privacy", "Privacy Policy"),
            ("/docs", "API Documentation"),
        ] {
            let (s, b) = t.get(uri).await;
            assert!(s == StatusCode::OK && b.contains(needle), "{uri}: missing {needle}");
        }
        // /tos is a permanent redirect to /terms (mirrors v2).
        let (s, h, _) = t.get_full("/tos").await;
        assert_eq!(s, StatusCode::MOVED_PERMANENTLY);
        assert_eq!(h.get("location").unwrap(), "/terms");
    }
}
