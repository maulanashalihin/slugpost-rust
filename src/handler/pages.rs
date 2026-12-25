use ntex::web::{self, HttpResponse};

use super::{html, WorkerState};
use crate::templates;

/// Public essential pages (port of v2 `templates/*.templ` SSR pages:
/// about, terms, privacy, api docs). Self-contained HTML with inline CSS —
/// no shell, no JS dependency. Static routes take precedence over the
/// `/{slug}` catch-all in posts::routes, but this module is merged first
/// in the router anyway so the intent stays explicit.
pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(web::resource("/about").route(web::get().to(about)));
    cfg.service(web::resource("/terms").route(web::get().to(terms)));
    cfg.service(web::resource("/privacy").route(web::get().to(privacy)));
    cfg.service(web::resource("/docs").route(web::get().to_with_state(docs)));
    cfg.service(web::resource("/tos").route(web::get().to(tos)));
}

/// "Last updated" line in the legal heroes (mirrors v2 main.go).
const LEGAL_UPDATED: &str = "July 26, 2026";

/// Cache policy for fully static pages (no user, no form, no per-request
/// data): browsers may reuse for a day, and Cloudflare may serve HITs
/// (`s-maxage` is the shared-cache signal). Dynamic HTML keeps the
/// stack default (`private, no-store`) — the handler-set value wins.
const STATIC_CACHE: &str = "public, max-age=86400, s-maxage=86400";

fn static_page(body: String) -> HttpResponse {
    let mut r = html(body);
    r.headers_mut().insert(
        ntex::http::header::CACHE_CONTROL,
        ntex::http::header::HeaderValue::from_static(STATIC_CACHE),
    );
    r
}

async fn about() -> HttpResponse {
    static_page(templates::s(templates::AboutT))
}

async fn terms() -> HttpResponse {
    static_page(templates::s(templates::TermsT {
        updated: LEGAL_UPDATED.into(),
    }))
}

async fn privacy() -> HttpResponse {
    static_page(templates::s(templates::PrivacyT {
        updated: LEGAL_UPDATED.into(),
    }))
}

async fn docs(s: &WorkerState, _: ()) -> HttpResponse {
    static_page(templates::s(templates::DocsT {
        base_url: s.cfg.base_url.clone(),
    }))
}

async fn tos() -> HttpResponse {
    static_page(templates::s(templates::TermsT {
        updated: LEGAL_UPDATED.into(),
    }))
}
