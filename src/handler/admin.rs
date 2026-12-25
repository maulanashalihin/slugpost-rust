use ntex::http::{header, HeaderMap, StatusCode};
use ntex::web::{self, HttpRequest, HttpResponse};

use super::{html, Ctx, WorkerState};
use crate::{audit, db, middleware as mw, templates};

pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(web::resource("/admin").route(web::get().to_with_state(page)));
    cfg.service(web::resource("/admin/review").route(web::get().to_with_state(review)));
    cfg.service(
        web::resource("/admin/review/{id}/approve").route(web::post().to_with_state(approve)),
    );
    cfg.service(web::resource("/admin/review/{id}/delete").route(web::post().to_with_state(purge)));
}

/// POST-redirect target for every review action (works with JS disabled).
const REVIEW_URL: &str = "/admin/review";

fn redirect_with_flash(to: &str, kind: &str, msg: &str) -> HttpResponse {
    let mut h = HeaderMap::new();
    h.insert(header::LOCATION, to.parse().unwrap());
    mw::flash::set_flash(&mut h, kind, msg);
    let mut r = HttpResponse::Ok()
        .status(StatusCode::SEE_OTHER)
        .body(ntex::util::Bytes::new());
    for (k, v) in h.iter() {
        if *k == header::SET_COOKIE {
            r.headers_mut().append(k.clone(), v.clone());
        } else {
            r.headers_mut().insert(k.clone(), v.clone());
        }
    }
    r
}

fn notice_of(ctx: &Ctx) -> (String, String) {
    match &ctx.flash {
        Some(f) => (f.kind.clone(), f.msg.clone()),
        None => (String::new(), String::new()),
    }
}

fn excerpt(content: &str) -> String {
    crate::markdown::preview(content, 200)
        .chars()
        .take(200)
        .collect()
}

fn public_url_of(base: &str, domain: &str, slug: &str) -> String {
    if domain.is_empty() {
        format!("{base}/{slug}")
    } else {
        format!("https://{domain}/{slug}")
    }
}

pub async fn page(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let _u = ctx.user.clone().unwrap();
    let (users, total, depth, mod_counts) = s
        .read(move |c| {
            let rows = db::users::list_recent(c, 100)?;
            let total = db::users::count_all(c)?;
            let depth = db::jobs::count(c)?;
            let mod_counts = db::posts::count_by_moderation(c)?;
            Ok::<_, rusqlite::Error>((rows, total, depth, mod_counts))
        })
        .unwrap_or_default();
    let items = users
        .into_iter()
        .map(|x| templates::AdminUser {
            email: x.email,
            role: x.role,
            verified: x.verified,
        })
        .collect();
    let (notice_kind, notice) = notice_of(&ctx);
    let body = templates::s(templates::AdminT {
        users: items,
        total_users: total,
        queue_depth: depth,
        pending_count: mod_counts.0,
        held_count: mod_counts.1,
        quarantined_count: mod_counts.2,
        notice_kind,
        notice,
    });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "Admin — SlugPost",
        super::posts::slug_user(&ctx),
        "",
        body,
    ))
}

/// Human review queue: pending (AI hold / not yet reviewed) first,
/// quarantined second, anonymous first in each bucket.
pub async fn review(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let _u = ctx.user.clone().unwrap();
    let base = s.cfg.base_url.trim_end_matches('/').to_string();
    let (rows, counts) = s
        .read(move |c| {
            let rows = db::posts::list_review_queue(c, 100)?;
            let counts = db::posts::count_by_moderation(c)?;
            Ok::<_, rusqlite::Error>((rows, counts))
        })
        .unwrap_or_default();
    let items = rows
        .into_iter()
        .map(|p| {
            let title = if p.title.trim().is_empty() {
                "Untitled".to_string()
            } else {
                p.title.clone()
            };
            templates::ReviewItem {
                id: p.id.clone(),
                title_or_untitled: title,
                excerpt: excerpt(&p.content),
                domain: p.domain.clone(),
                is_anon: p.author_id.is_none(),
                moderation_status: p.moderation_status.clone(),
                label: p.moderation_label.clone(),
                reason: p.moderation_reason.clone(),
                has_verdict: !p.moderation_label.is_empty() || !p.moderation_reason.is_empty(),
                created_fmt: templates::fmt_date(&p.created_at),
                public_url: public_url_of(&base, &p.domain, &p.slug),
            }
        })
        .collect::<Vec<_>>();
    let has_items = !items.is_empty();
    let (notice_kind, notice) = notice_of(&ctx);
    let body = templates::s(templates::AdminReviewT {
        items,
        has_items,
        pending_count: counts.0,
        held_count: counts.1,
        quarantined_count: counts.2,
        notice_kind,
        notice,
        csrf: ctx.csrf.clone(),
    });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "Review queue — SlugPost",
        super::posts::slug_user(&ctx),
        "",
        body,
    ))
}

/// Approve a queued post: pending → verified, quarantined → restored.
/// Idempotent: already-reviewed posts just report back.
pub async fn approve(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let admin = ctx
        .user
        .clone()
        .map(|u| u.id.to_string())
        .unwrap_or_default();
    let row = s.read(|c| db::posts::by_id(c, &id)).unwrap_or(None);
    let Some(p) = row else {
        return redirect_with_flash(REVIEW_URL, "error", "Post not found.");
    };
    let pool = s.pool.clone();
    let pid = id.clone();
    let status = p.moderation_status.clone();
    let done = match status.as_str() {
        "quarantined" => db::write(&pool, move |c| db::posts::restore(c, &pid))
            .await
            .unwrap_or(false),
        "pending" | "held" => db::write(&pool, move |c| {
            db::posts::set_verdict(c, &pid, "verified", "", "")
        })
        .await
        .unwrap_or(false),
        _ => false,
    };
    if !done {
        return redirect_with_flash(REVIEW_URL, "info", "Post was already reviewed.");
    }
    audit::log(&s.cfg.db_path, "admin_approve", &id, &admin, "", "");
    let msg = if status == "quarantined" {
        "Post restored and public."
    } else {
        "Post approved."
    };
    redirect_with_flash(REVIEW_URL, "success", msg)
}

/// Permanent admin delete (quarantined or pending). Irreversible by design —
/// quarantine is the reversible step; this is the final one. Audit-logged.
pub async fn purge(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let admin = ctx
        .user
        .clone()
        .map(|u| u.id.to_string())
        .unwrap_or_default();
    let row = s.read(|c| db::posts::by_id(c, &id)).unwrap_or(None);
    let Some(p) = row else {
        return redirect_with_flash(REVIEW_URL, "error", "Post not found.");
    };
    if !["pending", "held", "quarantined"].contains(&p.moderation_status.as_str()) {
        return redirect_with_flash(REVIEW_URL, "info", "Only queued posts can be deleted here.");
    }
    let detail = format!("{}: {}", p.moderation_label, p.moderation_reason);
    let pool = s.pool.clone();
    let pid = id.clone();
    let n: i64 = db::write(&pool, move |c| {
        Ok::<_, rusqlite::Error>(
            c.execute("DELETE FROM posts WHERE id=?", [pid])
                .unwrap_or(0) as i64,
        )
    })
    .await
    .unwrap_or(0);
    if n == 0 {
        return redirect_with_flash(REVIEW_URL, "error", "Post not found.");
    }
    audit::log(&s.cfg.db_path, "admin_purge", &id, &admin, "", &detail);
    redirect_with_flash(REVIEW_URL, "success", "Post permanently deleted.")
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use ntex::http::{header, StatusCode};

    async fn promote(state: &crate::handler::Shared, email: &str) {
        let pool = state.pool.clone();
        let email = email.to_string();
        crate::db::write(&pool, move |c| {
            c.execute("UPDATE users SET role='admin' WHERE email=?", [email])?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
    }

    async fn promote_and_relogin(t: &mut testsupport::T, email: &str) {
        promote(&t.state, email).await;
        let form = format!("email={email}&password=password123");
        let (s, h, _) = t.post("/login", &form).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/");
    }

    async fn anon_post(pool: &super::super::db::Pool, slug: &str, content: &str) {
        let pool = pool.clone();
        let (slug, content) = (slug.to_string(), content.to_string());
        crate::db::write(&pool, move |c| {
            crate::db::posts::create(
                c,
                &crate::db::posts::NewPost {
                    id: format!("01ADM{slug}"),
                    slug: slug.clone(),
                    domain: "".into(),
                    content: content.clone(),
                    title: "T".into(),
                    format: "markdown".into(),
                    edit_token_hash: format!("tok-{slug}"),
                    edit_token: format!("raw-{slug}"),
                    author_id: None,
                    status: "published".into(),
                    scheduled_at: None,
                    expires_at: None,
                    builder_doc: "".into(),
                    builder_fonts: "".into(),
                    description: "".into(),
                    visibility: "public".into(),
                },
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
    }

    #[ntex::test]
    async fn admin_page_forbidden_then_allowed() {
        let mut t = testsupport::T::login("adm@t.id").await;
        // non-admin: 403
        let (s, _) = t.get("/admin").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // promote + re-login (role is read at login)
        promote(&t.state, "adm@t.id").await;
        let (s, h, _) = t
            .post("/login", "email=adm@t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/");
        let (s, b) = t.get("/admin").await;
        assert!(
            s == StatusCode::OK && b.contains("queue depth") && b.contains("adm@t.id"),
            "{b}"
        );
        let (s, _) = t.get("/admin/review").await;
        assert_eq!(s, StatusCode::OK);
    }

    #[ntex::test]
    async fn review_guards() {
        let mut t = testsupport::T::new(true).await;
        // anon -> login
        let (s, h, _) = t.post("/admin/review", "").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/login");
        // authed non-admin -> 403 on all four endpoints
        let mut t = testsupport::T::login("guard@t.id").await;
        let (s2, _) = t.get("/admin/review").await;
        assert_eq!(s2, StatusCode::FORBIDDEN);
        let (s2, _, _) = t.post("/admin/review/xyz/approve", "csrf_token=x").await;
        assert_eq!(s2, StatusCode::FORBIDDEN);
        let (s2, _, _) = t.post("/admin/review/xyz/delete", "csrf_token=x").await;
        assert_eq!(s2, StatusCode::FORBIDDEN);
    }

    #[ntex::test]
    async fn approve_and_purge_flow() {
        let mut t = testsupport::T::login("mod@t.id").await;
        promote_and_relogin(&mut t, "mod@t.id").await;
        anon_post(&t.state.pool, "spam-one", "togel online deposit pulsa").await;
        anon_post(&t.state.pool, "nice-one", "sourdough recipe").await;
        // Quarantine one directly (as the worker would on a confident hit).
        let pool = t.state.pool.clone();
        crate::db::write(&pool, |c| {
            crate::db::posts::set_verdict(
                c,
                "01ADMspam-one",
                "quarantined",
                "gambling",
                "Lottery links.",
            )
        })
        .await
        .unwrap();
        // Queue shows both, quarantined flagged with its label.
        let (s, b) = t.get("/admin/review").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            b.contains("spam-one") && b.contains("nice-one") && b.contains("gambling"),
            "{b}"
        );
        // Unknown id 404s (no 500).
        let (s, _, _) = t.post("/admin/review/nope/approve", "csrf_token=x").await;
        assert_eq!(
            s,
            StatusCode::SEE_OTHER,
            "unknown id redirects with an error flash"
        );
        // Approve the pending one -> verified, gone from the queue.
        let (s, h, _) = t
            .post("/admin/review/01ADMnice-one/approve", "csrf_token=x")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/admin/review");
        let v: String = testsupport::q(
            &t.state,
            "SELECT moderation_status FROM posts WHERE id='01ADMnice-one'",
        )
        .await;
        assert_eq!(v, "verified");
        // Restore the quarantined one -> public again.
        let (s, h, _) = t
            .post("/admin/review/01ADMspam-one/approve", "csrf_token=x")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/admin/review");
        let v: String = testsupport::q(
            &t.state,
            "SELECT moderation_status FROM posts WHERE id='01ADMspam-one'",
        )
        .await;
        assert_eq!(v, "verified");
        let (s, b) = t.get("/admin/review").await;
        assert!(
            s == StatusCode::OK && !b.contains("spam-one") && !b.contains("nice-one"),
            "{b}"
        );
        // Re-quarantine + purge the spam one -> gone from the DB.
        let pool = t.state.pool.clone();
        crate::db::write(&pool, |c| {
            crate::db::posts::set_verdict(
                c,
                "01ADMspam-one",
                "quarantined",
                "gambling",
                "Lottery links.",
            )
        })
        .await
        .unwrap();
        let (s, h, _) = t
            .post("/admin/review/01ADMspam-one/delete", "csrf_token=x")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/admin/review");
        let n: i64 = testsupport::q(
            &t.state,
            "SELECT COUNT(*) FROM posts WHERE id='01ADMspam-one'",
        )
        .await;
        assert_eq!(n, 0);
    }

    #[ntex::test]
    async fn admin_requires_login() {
        let t = testsupport::T::new(true).await;
        let (s, h, _) = testsupport::T::anon(&t.state)
            .await
            .get_full("/admin")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/login");
    }

    #[ntex::test]
    async fn remember_me_extends_session() {
        let mut t = testsupport::T::new(true).await;
        let (s, _, _) = t
            .post("/register", "email=rem@t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        // verify directly (skip the helper: we need two separate logins)
        let pool = t.state.pool.clone();
        let (raw, hash) = crate::auth::token::new_token();
        crate::db::write(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='rem@t.id'", [], |r| {
                r.get(0)
            })?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _) = t.get(&format!("/verify?token={raw}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        // short session (no remember)
        let (s, _, _) = t
            .post("/login", "email=rem@t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let short: i64 = testsupport::q(
            &t.state,
            "SELECT expires_at FROM sessions ORDER BY rowid DESC LIMIT 1",
        )
        .await;
        // long session (remember=1) — compare DB expiry directly
        let (s, _, _) = t
            .post("/login", "email=rem@t.id&password=password123&remember=1")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let long: i64 = testsupport::q(
            &t.state,
            "SELECT expires_at FROM sessions ORDER BY rowid DESC LIMIT 1",
        )
        .await;
        assert!(
            long > short,
            "remember must extend expiry: short={short} long={long}"
        );
        assert!(
            long - short > 30 * 24 * 3600,
            "remember adds ~89 days: short={short} long={long}"
        );
    }

    #[ntex::test]
    async fn login_sets_max_age_from_expiry() {
        let mut t = testsupport::T::new(true).await;
        let (s, _, _) = t
            .post("/register", "email=ma@t.id&password=password123")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let pool = t.state.pool.clone();
        let (raw, hash) = crate::auth::token::new_token();
        crate::db::write(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email='ma@t.id'", [], |r| {
                r.get(0)
            })?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _) = t.get(&format!("/verify?token={raw}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, h, _) = t
            .post("/login", "email=ma@t.id&password=password123&remember=1")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let set: String = h
            .get_all(header::SET_COOKIE)
            .map(|v| v.to_str().unwrap().to_string())
            .collect::<Vec<_>>()
            .join("; ");
        assert!(
            set.contains("Max-Age=7776") || set.contains("Max-Age=7775"),
            "90d cookie: {set}"
        );
    }
}
