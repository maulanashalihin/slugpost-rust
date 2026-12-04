use axum::{
    Router,
    extract::{Multipart, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};

use super::{AppState, Ctx};
use crate::{db, s3::S3, templates};

/// Media + S3 (port of v2 handlers/media.go, s3.go + services).
/// Server-side upload processes images to JPEG (1200px / 1200x630 cover),
/// stores them in Wasabi (public-read, 1y cache) and serves them back
/// through the /media/* proxy. Canonical asset URLs are proxy URLs, so
/// presigned direct uploads stay private and still resolve.
pub fn routes() -> Router<AppState> {
    let authed = Router::new()
        .route("/assets", get(assets_page))
        .route_layer(axum::middleware::from_fn(super::require_auth));
    Router::new()
        .route("/api/assets", get(list))
        .route("/api/assets/upload", post(upload))
        .route("/api/upload-thumbnail", post(upload_thumbnail))
        .route("/api/assets/{id}", delete(destroy))
        .route("/api/s3/signed-url", post(signed_url))
        .route("/api/s3/public-url/{file_key}", get(s3_public_url))
        .route("/api/s3/health", get(s3_health))
        .route("/media/{*key}", get(proxy))
        .merge(authed)
}

fn json_err(status: StatusCode, msg: &str) -> (StatusCode, HeaderMap, String) {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    (status, h, format!("{{\"success\":false,\"error\":\"{msg}\"}}"))
}

fn json_ok(v: serde_json::Value) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], v.to_string())
}

fn uid(ctx: &Ctx) -> Result<i64, (StatusCode, HeaderMap, String)> {
    ctx.user
        .as_ref()
        .map(|u| u.id)
        .ok_or_else(|| json_err(StatusCode::UNAUTHORIZED, "authentication required"))
}

fn s3_or_503(s: &AppState) -> Result<S3, (StatusCode, HeaderMap, String)> {
    S3::from_config(&s.cfg)
        .ok_or_else(|| json_err(StatusCode::SERVICE_UNAVAILABLE, "media storage is not configured"))
}

const MAX_BYTES: usize = 10 * 1024 * 1024;

fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut out: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') { c } else { '_' })
        .collect();
    out = out.trim().replace(' ', "_");
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    if out.is_empty() || out == "." {
        out = "upload".to_string();
    }
    if out.len() > 100 {
        out.truncate(100);
    }
    out
}

/// Read one multipart file field with a hard size cap. The total
/// Content-Length is checked first so oversized bodies are rejected
/// before buffering (multer buffers the whole field otherwise).
async fn read_upload(mp: Multipart, content_len: Option<u64>) -> Result<(String, Vec<u8>), (StatusCode, String)> {
    if content_len.is_some_and(|n| n > (MAX_BYTES + 1024 * 1024) as u64) {
        return Err((StatusCode::BAD_REQUEST, "file too large (max 10MB)".to_string()));
    }
    let mut mp = mp;
    while let Some(field) = mp.next_field().await.map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))? {
        if field.name() != Some("file") {
            continue;
        }
        let name = sanitize_filename(field.file_name().unwrap_or("upload"));
        let bytes = field.bytes().await.map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if bytes.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "empty file".to_string()));
        }
        if bytes.len() > MAX_BYTES {
            return Err((StatusCode::BAD_REQUEST, "file too large (max 10MB)".to_string()));
        }
        return Ok((name, bytes.to_vec()));
    }
    Err((StatusCode::BAD_REQUEST, "missing file field".to_string()))
}

fn new_ulid() -> String {
    use rand::RngCore;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    let rand = u128::from_be_bytes(b) & ((1u128 << 80) - 1);
    ulid::Ulid::from_parts(now_ms, rand).to_string()
}

fn process_image(bytes: &[u8], cover: Option<(u32, u32)>, quality: u8) -> Result<Vec<u8>, String> {
    use image::ImageFormat;
    let fmt = image::guess_format(bytes).map_err(|_| "unsupported image format".to_string())?;
    match fmt {
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP => {}
        _ => return Err("unsupported image format (jpeg/png/gif/webp only)".to_string()),
    }
    let img = image::load_from_memory(bytes).map_err(|_| "could not decode image".to_string())?;
    let img = match cover {
        Some((w, h)) => img.resize_to_fill(w, h, image::imageops::FilterType::Triangle),
        None => img.resize(1200, 1200, image::imageops::FilterType::Triangle),
    };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&img)
        .map_err(|e| format!("jpeg encode failed: {e}"))?;
    Ok(out)
}

fn proxy_url(s: &AppState, key: &str) -> String {
    format!("{}/media/{}", s.cfg.base_url.trim_end_matches('/'), key.trim_start_matches('/'))
}

#[derive(Serialize)]
struct AssetView {
    id: String,
    #[serde(rename = "type")]
    asset_type: String,
    url: String,
    mime_type: String,
    name: String,
    size: i64,
    s3_key: String,
    created_at: String,
}

fn view_of(s: &AppState, a: &db::assets::AssetRow) -> AssetView {
    AssetView {
        id: a.id.clone(),
        asset_type: a.asset_type.clone(),
        url: proxy_url(s, &a.s3_key),
        mime_type: a.mime_type.clone(),
        name: a.name.clone(),
        size: a.size,
        s3_key: a.s3_key.clone(),
        created_at: templates::fmt_rfc3339(&a.created_at),
    }
}

async fn upload(State(s): State<AppState>, ctx: Ctx, headers: HeaderMap, mp: Multipart) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let Ok(store) = s3_or_503(&s) else {
        return json_err(StatusCode::SERVICE_UNAVAILABLE, "media storage is not configured").into_response();
    };
    let len = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    let (name, bytes) = match read_upload(mp, len).await {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m).into_response(),
    };
    let out = match process_image(&bytes, None, 82) {
        Ok(v) => v,
        Err(m) => return json_err(StatusCode::BAD_REQUEST, &m).into_response(),
    };
    let id = new_ulid();
    let key = format!("assets/{id}.jpg");
    if store.put(&key, out.clone(), "image/jpeg").await.is_err() {
        return json_err(StatusCode::BAD_GATEWAY, "upload to storage failed").into_response();
    }
    let url = proxy_url(&s, &key);
    let pool = s.pool.clone();
    let (iid, iname, iurl) = (id.clone(), name.clone(), url.clone());
    let size = out.len() as i64;
    let saved = db::blocking(&pool, move |c| {
        db::assets::create(c, &iid, user_id, "image", &iurl, "image/jpeg", &iname, size, &key)?;
        Ok::<_, rusqlite::Error>(db::assets::list_by_user(c, user_id)?.into_iter().find(|a| a.id == iid))
    })
    .await
    .unwrap_or(None);
    let Some(row) = saved else {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to save asset").into_response();
    };
    json_ok(serde_json::json!({"success": true, "asset": serde_json::to_value(view_of(&s, &row)).unwrap()})).into_response()
}

async fn upload_thumbnail(State(s): State<AppState>, ctx: Ctx, headers: HeaderMap, mp: Multipart) -> impl IntoResponse {
    let Ok(_) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let Ok(store) = s3_or_503(&s) else {
        return json_err(StatusCode::SERVICE_UNAVAILABLE, "media storage is not configured").into_response();
    };
    let len = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    let (_, bytes) = match read_upload(mp, len).await {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m).into_response(),
    };
    let out = match process_image(&bytes, Some((1200, 630)), 85) {
        Ok(v) => v,
        Err(m) => return json_err(StatusCode::BAD_REQUEST, &m).into_response(),
    };
    let key = format!("thumbnails/{}.jpg", new_ulid());
    if store.put(&key, out, "image/jpeg").await.is_err() {
        return json_err(StatusCode::BAD_GATEWAY, "upload to storage failed").into_response();
    }
    // No asset record (mirrors v2 UploadThumbnail).
    json_ok(serde_json::json!({"success": true, "url": proxy_url(&s, &key)})).into_response()
}

async fn list(State(s): State<AppState>, ctx: Ctx) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let pool = s.pool.clone();
    let rows = db::blocking(&pool, move |c| db::assets::list_by_user(c, user_id))
        .await
        .unwrap_or_default();
    let assets: Vec<AssetView> = rows.iter().map(|a| view_of(&s, a)).collect();
    json_ok(serde_json::json!({"success": true, "assets": assets})).into_response()
}

async fn destroy(State(s): State<AppState>, ctx: Ctx, Path(id): Path<String>) -> impl IntoResponse {
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let pool = s.pool.clone();
    let iid = id.clone();
    let key = db::blocking(&pool, move |c| db::assets::delete_owned(c, &iid, user_id))
        .await
        .unwrap_or(None);
    let Some(k) = key else {
        return json_err(StatusCode::NOT_FOUND, "asset not found").into_response();
    };
    // S3 delete is best-effort (row is already gone).
    if let Some(store) = S3::from_config(&s.cfg) {
        let _ = store.delete(&k).await;
    }
    json_ok(serde_json::json!({"success": true})).into_response()
}

#[derive(Deserialize, Default)]
struct SignedUrlBody {
    #[serde(default)]
    filename: String,
    #[serde(default, rename = "contentType")]
    content_type: String,
}

async fn signed_url(State(s): State<AppState>, ctx: Ctx, axum::Json(b): axum::Json<SignedUrlBody>) -> impl IntoResponse {
    let Ok(_) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    let Ok(store) = s3_or_503(&s) else {
        return json_err(StatusCode::SERVICE_UNAVAILABLE, "media storage is not configured").into_response();
    };
    if b.filename.trim().is_empty() || !b.content_type.starts_with("image/") {
        return json_err(StatusCode::BAD_REQUEST, "filename and image contentType are required").into_response();
    }
    let key = format!("assets/{}", sanitize_filename(&b.filename));
    match store.presign_put(&key, 3600) {
        Ok((signed, _)) => json_ok(serde_json::json!({"data": {
            "signedUrl": signed,
            "publicUrl": proxy_url(&s, &key),
            "fileKey": key,
            "bucket": store.bucket(),
            "expiresIn": 3600,
        }}))
        .into_response(),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e).into_response(),
    }
}

async fn s3_public_url(State(s): State<AppState>, ctx: Ctx, Path(file_key): Path<String>) -> impl IntoResponse {
    let Ok(_) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required").into_response();
    };
    if S3::from_config(&s.cfg).is_none() {
        return json_err(StatusCode::SERVICE_UNAVAILABLE, "media storage is not configured").into_response();
    }
    json_ok(serde_json::json!({"url": proxy_url(&s, &file_key)})).into_response()
}

async fn s3_health(State(s): State<AppState>) -> impl IntoResponse {
    let Some(store) = S3::from_config(&s.cfg) else {
        return json_err(StatusCode::SERVICE_UNAVAILABLE, "media storage is not configured").into_response();
    };
    match store.head_bucket().await {
        Ok(()) => json_ok(serde_json::json!({"status": "ok", "bucket": store.bucket(), "endpoint": store.endpoint()})).into_response(),
        Err(e) => json_err(StatusCode::BAD_GATEWAY, &e).into_response(),
    }
}

/// Public object proxy with immutable 1y cache (mirrors v2 ProxyAsset).
async fn proxy(State(s): State<AppState>, Path(key): Path<String>) -> impl IntoResponse {
    let Some(store) = S3::from_config(&s.cfg) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    // Block traversal + non-asset prefixes (v2 serves assets|thumbnails).
    if key.contains("..") || !(key.starts_with("assets/") || key.starts_with("thumbnails/")) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    match store.get(&key).await {
        Ok((bytes, ct)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, ct),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable".to_string()),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

// --- /assets page ---

fn fmt_size(n: i64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1048576.0)
    } else {
        format!("{:.0} KB", (n as f64 / 1024.0).max(1.0))
    }
}

async fn assets_page(State(s): State<AppState>, ctx: Ctx) -> impl IntoResponse {
    let user_id = ctx.user.as_ref().map(|u| u.id).unwrap();
    let pool = s.pool.clone();
    let rows = db::blocking(&pool, move |c| db::assets::list_by_user(c, user_id))
        .await
        .unwrap_or_default();
    let items: Vec<templates::AssetItem> = rows
        .iter()
        .map(|a| templates::AssetItem {
            id: a.id.clone(),
            url: proxy_url(&s, &a.s3_key),
            name: a.name.clone(),
            mime_type: a.mime_type.clone(),
            size_fmt: fmt_size(a.size),
            created_fmt: templates::fmt_date(&a.created_at),
            search_text: format!("{} {}", a.name.to_lowercase(), a.mime_type.to_lowercase()),
        })
        .collect();
    let has = !items.is_empty();
    let body = templates::s(templates::AssetsT { items, has_assets: has });
    Html(templates::slug_page_with_title(&ctx.csrf, "Assets — SlugPost", super::posts::slug_user(&ctx), "assets", body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use super::process_image;
    use axum::http::StatusCode;
    use std::sync::Arc;

    /// Blank Wasabi keys so tests never touch the real bucket even when
    /// the developer .env has them set (test_with loads real env).
    fn hermetic(t: &mut testsupport::T) {
        let mut cfg = (*t.state.cfg).clone();
        cfg.wasabi_access_key = String::new();
        cfg.wasabi_secret_key = String::new();
        cfg.wasabi_bucket = String::new();
        cfg.wasabi_endpoint = String::new();
        t.state.cfg = Arc::new(cfg);
        t.app = super::super::router(t.state.clone());
    }

    fn red_png() -> Vec<u8> {
        use image::ImageEncoder;
        let rgb = image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0]));
        let mut buf = Vec::new();
        image::codecs::png::PngEncoder::new(&mut buf)
            .write_image(&rgb.into_raw(), 8, 8, image::ExtendedColorType::Rgb8)
            .unwrap();
        buf
    }

    #[test]
    fn image_processing_converts_to_jpeg() {
        let out = process_image(&red_png(), None, 82).unwrap();
        assert!(out.starts_with(&[0xFF, 0xD8, 0xFF]), "must be JPEG");
        let img = image::load_from_memory(&out).unwrap();
        assert!(img.width() <= 1200 && img.height() <= 1200);
        let thumb = process_image(&red_png(), Some((1200, 630)), 85).unwrap();
        let img = image::load_from_memory(&thumb).unwrap();
        assert_eq!((img.width(), img.height()), (1200, 630));
        assert!(process_image(b"not an image", None, 82).is_err());
    }

    #[test]
    fn sanitize_names() {
        assert_eq!(super::sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(super::sanitize_filename(""), "upload");
        assert_eq!(super::sanitize_filename("a b.png"), "a_b.png");
    }

    #[tokio::test]
    async fn pages_require_auth_and_api_guards() {
        let mut t = testsupport::T::new(true);
        let (s, h, _) = t.get_full("/assets").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get("location").unwrap(), "/login");
        let (s, _, _) = t.post_multipart("/api/assets/upload", "a.png", "image/png", &red_png()).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, b) = t.get_json("/api/assets").await;
        assert!(s == StatusCode::UNAUTHORIZED && b.contains("authentication required"), "{b}");
        let (s, _) = t.get("/media/assets/x.jpg").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn unconfigured_s3_is_503() {
        let mut t = testsupport::T::login("m@t.id").await;
        hermetic(&mut t);
        let (s, _, b) = t.post_multipart("/api/assets/upload", "a.png", "image/png", &red_png()).await;
        assert!(s == StatusCode::SERVICE_UNAVAILABLE && b.contains("not configured"), "{b}");
        let (s, _, b) = t.post_multipart("/api/upload-thumbnail", "a.png", "image/png", &red_png()).await;
        assert!(s == StatusCode::SERVICE_UNAVAILABLE && b.contains("not configured"), "{b}");
        let (s, _) = t.get("/media/assets/x.jpg").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, b) = t.get_full("/api/s3/health").await;
        assert!(s == StatusCode::SERVICE_UNAVAILABLE && b.contains("not configured"), "{b}");
        let (s, b) = t.get("/assets").await;
        assert!(s == StatusCode::OK && b.contains("No images yet"), "{b}");
        let (s, b) = t.get_json("/api/assets").await;
        assert!(s == StatusCode::OK && b.contains("\"assets\":[]"), "{b}");
    }

    #[tokio::test]
    async fn delete_unknown_is_404() {
        let mut t = testsupport::T::login("md@t.id").await;
        hermetic(&mut t);
        let (s, _, b) = t.delete("/api/assets/01NOPE").await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("not found"), "{b}");
    }
}
