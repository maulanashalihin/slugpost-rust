use ntex::http::StatusCode;
use ntex::web::{self, HttpRequest, HttpResponse};

use super::{html, Ctx, WorkerState};
use crate::{auth, db, templates};

/// Account settings (port of v2 AppHandler profile + ApiKey pages).
/// Profile + API key live here; AI providers arrive in the AI phase.
pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(web::resource("/setting").route(web::get().to_with_state(profile_page)));
    cfg.service(web::resource("/setting/api-key").route(web::get().to_with_state(api_key_page)));
    cfg.service(web::resource("/setting/profile").route(web::post().to_with_state(save_profile)));
    cfg.service(
        web::resource("/setting/api-key/status").route(web::get().to_with_state(key_status)),
    );
    cfg.service(
        web::resource("/setting/api-key/generate").route(web::post().to_with_state(key_generate)),
    );
    cfg.service(
        web::resource("/setting/api-key/revoke").route(web::post().to_with_state(key_revoke)),
    );
    cfg.service(
        web::resource("/setting/api-key/tokens/{id}/revoke")
            .route(web::post().to_with_state(token_revoke)),
    );
}

fn json_err(status: StatusCode, msg: &str) -> HttpResponse {
    HttpResponse::Ok()
        .status(status)
        .content_type("application/json")
        .body(format!("{{\"success\":false,\"error\":\"{msg}\"}}"))
}

fn json_ok(v: serde_json::Value) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("application/json")
        .body(v.to_string())
}

fn uid(ctx: &Ctx) -> Result<i64, HttpResponse> {
    ctx.user
        .as_ref()
        .map(|u| u.id)
        .ok_or_else(|| json_err(StatusCode::UNAUTHORIZED, "authentication required"))
}

fn masked(raw: &str) -> String {
    if raw.len() > 13 {
        format!("{}…{}", &raw[..9], &raw[raw.len() - 4..])
    } else {
        "slugpost_…".to_string()
    }
}

pub(crate) fn new_raw_key() -> String {
    use rand::RngCore;
    let mut b = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut b);
    format!(
        "slugpost_{}",
        b.iter().map(|x| format!("{x:02x}")).collect::<String>()
    )
}

async fn profile_page(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let user_id = ctx.user.as_ref().map(|u| u.id).unwrap();
    let row = s
        .read(move |c| db::users::profile(c, user_id))
        .unwrap_or(None);
    let (name, email, avatar, website) = row.unwrap_or_default();
    let theme = s
        .read(move |c| db::users::theme(c, user_id))
        .unwrap_or_else(|_| "paper".to_string());
    let initial = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string());
    let body = templates::s(templates::SettingT {
        name: name.clone(),
        display_name: if name.trim().is_empty() {
            "Unnamed".into()
        } else {
            name.clone()
        },
        email,
        avatar,
        initial,
        website,
        theme,
    });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "Settings — SlugPost",
        super::posts::slug_user(&ctx),
        "",
        body,
    ))
}

#[derive(serde::Deserialize, Default)]
struct ProfileBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    avatar: String,
    #[serde(default)]
    website: String,
    #[serde(default)]
    theme: String,
}

async fn save_profile(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    b: web::types::Json<ProfileBody>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let b = b.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let mut name = b.name.trim().to_string();
    if name.chars().count() > 60 {
        name = name.chars().take(60).collect();
    }
    let website = b.website.trim().to_string();
    if website.len() > 200 {
        return json_err(StatusCode::BAD_REQUEST, "website URL too long");
    }
    if !website.is_empty() && !(website.starts_with("http://") || website.starts_with("https://")) {
        return json_err(
            StatusCode::BAD_REQUEST,
            "website must start with http:// or https://",
        );
    }
    let theme = b.theme.trim().to_string();
    if !crate::validate::site_theme(&theme).is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "theme must be paper or clean");
    }
    let pool = s.pool.clone();
    let avatar = b.avatar.trim().to_string();
    let res = db::write(&pool, move |c| {
        db::users::update_profile(c, user_id, &name, &avatar, &website)?;
        if !theme.is_empty() {
            db::users::set_theme(c, user_id, &theme)?;
        }
        Ok::<(), rusqlite::Error>(())
    })
    .await;
    if res.is_err() {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to save profile");
    }
    json_ok(serde_json::json!({"success": true}))
}

async fn api_key_page(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let user_id = ctx.user.as_ref().map(|u| u.id).unwrap();
    let hash = s
        .read(move |c| db::users::api_key_hash(c, user_id))
        .unwrap_or(None);
    let has_key = hash.is_some_and(|h| !h.is_empty());
    let tokens = s
        .read(move |c| db::tokens::list_by_user(c, user_id))
        .unwrap_or_default()
        .into_iter()
        .map(|t| templates::ApiKeyTokenT {
            id: t.id,
            name: t.name,
            suffix: t.key_suffix,
            created_at: t.created_at.split(' ').next().unwrap_or("").to_string(),
            last_used_at: t.last_used_text,
        })
        .collect();
    let body = templates::s(templates::ApiKeyT { has_key, tokens });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "API Key — SlugPost",
        super::posts::slug_user(&ctx),
        "",
        body,
    ))
}

async fn key_status(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    // Masked display needs the raw key, which is never stored — so the
    // status only reports presence. The masked value is shown once, at
    // generation time (mirrors v2's one-time reveal).
    let has = s
        .read(move |c| {
            Ok::<_, rusqlite::Error>(
                db::users::api_key_hash(c, user_id)?.is_some_and(|h| !h.is_empty())
                    || !db::tokens::list_by_user(c, user_id)?.is_empty(),
            )
        })
        .unwrap_or(false);
    json_ok(serde_json::json!({"has_api_key": has, "masked": null}))
}

async fn key_generate(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let raw = new_raw_key();
    let hash = auth::token::hash_token(&raw);
    let pool = s.pool.clone();
    if db::write(&pool, move |c| {
        db::users::set_api_key_hash(c, user_id, &hash)
    })
    .await
    .is_err()
    {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to generate key");
    }
    json_ok(
        serde_json::json!({"success": true, "api_key": raw, "masked": masked(&raw), "message": "API key generated. Save it now — it won't be shown again."}),
    )
}

async fn key_revoke(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let pool = s.pool.clone();
    if db::write(&pool, move |c| db::users::clear_api_key(c, user_id))
        .await
        .is_err()
    {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to revoke key");
    }
    json_ok(serde_json::json!({"success": true}))
}

async fn token_revoke(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<i64>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let pool = s.pool.clone();
    let ok = db::write(&pool, move |c| db::tokens::revoke(c, id, user_id))
        .await
        .unwrap_or(false);
    if ok {
        json_ok(serde_json::json!({"success": true}))
    } else {
        json_err(StatusCode::NOT_FOUND, "token not found")
    }
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use ntex::http::StatusCode;

    #[ntex::test]
    async fn settings_guards_and_flow() {
        let mut t = testsupport::T::new(true).await;
        for uri in ["/setting", "/setting/api-key"] {
            let (s, h, _) = t.get_full(uri).await;
            assert_eq!(s, StatusCode::SEE_OTHER, "{uri}");
            assert_eq!(h.get("location").unwrap(), "/login");
        }
        let (s, _) = t.get_json("/setting/api-key/status").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let mut t = testsupport::T::login("set@t.id").await;
        for (uri, needle) in [
            ("/setting", "Save changes"),
            ("/setting/api-key", "Generate API key"),
        ] {
            let (s, b) = t.get(uri).await;
            assert!(s == StatusCode::OK && b.contains(needle), "{uri}: {b}");
        }
        // status: none yet
        let (s, b) = t.get_json("/setting/api-key/status").await;
        assert!(
            s == StatusCode::OK && b.contains("\"has_api_key\":false"),
            "{b}"
        );
        // generate → status true
        let (s, _, b) = t.post_json("/setting/api-key/generate", "{}").await;
        assert!(s == StatusCode::OK && b.contains("slugpost_"), "{b}");
        let (s, b) = t.get_json("/setting/api-key/status").await;
        assert!(
            s == StatusCode::OK && b.contains("\"has_api_key\":true"),
            "{b}"
        );
        // profile save + validation
        let (s, _, b) = t
            .post_json(
                "/setting/profile",
                "{\"name\":\"Ada\",\"website\":\"not-a-url\"}",
            )
            .await;
        assert!(s == StatusCode::BAD_REQUEST && b.contains("http"), "{b}");
        let (s, _, b) = t
            .post_json(
                "/setting/profile",
                "{\"name\":\"Ada\",\"website\":\"https://ada.example\"}",
            )
            .await;
        assert!(s == StatusCode::OK && b.contains("true"), "{b}");
        let name: String =
            testsupport::q(&t.state, "SELECT name FROM users WHERE email='set@t.id'").await;
        assert_eq!(name, "Ada");
        // site theme: default paper, invalid rejected, clean accepted.
        let theme: String =
            testsupport::q(&t.state, "SELECT theme FROM users WHERE email='set@t.id'").await;
        assert_eq!(theme, "paper");
        let (s, _, b) = t
            .post_json("/setting/profile", "{\"theme\":\"nope\"}")
            .await;
        assert!(s == StatusCode::BAD_REQUEST && b.contains("theme"), "{b}");
        let (s, _, b) = t
            .post_json("/setting/profile", "{\"theme\":\"clean\"}")
            .await;
        assert!(s == StatusCode::OK && b.contains("true"), "{b}");
        let theme: String =
            testsupport::q(&t.state, "SELECT theme FROM users WHERE email='set@t.id'").await;
        assert_eq!(theme, "clean");
        let (s, b) = t.get("/setting").await;
        assert!(s == StatusCode::OK && b.contains("clean"), "{b}");
        // revoke → status false
        let (s, _, _) = t.post_json("/setting/api-key/revoke", "{}").await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = t.get_json("/setting/api-key/status").await;
        assert!(
            s == StatusCode::OK && b.contains("\"has_api_key\":false"),
            "{b}"
        );
    }
}
