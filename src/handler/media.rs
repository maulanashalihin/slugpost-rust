use std::time::Duration;

use futures_util::TryStreamExt;
use ntex::http::{header, StatusCode};
use ntex::web::{self, HttpRequest, HttpResponse};
use serde::Serialize;

use super::{html, Ctx, WorkerState};
use crate::{db, s3::S3, templates};

/// Media + S3 (port of v2 handlers/media.go, s3.go + services).
/// Server-side upload processes images to lossy WebP (1200px) and
/// thumbnails to JPEG (1200x630 cover), stores them in Wasabi
/// (public-read, 1y cache) and serves them back through the /media/*
/// proxy. Canonical asset URLs are proxy URLs.
///
/// Uploads are LOGIN-ONLY (every write handler 401s without a session;
/// anon gets nothing to upload with). There is deliberately no
/// presigned/direct-to-storage upload: client-held PUTs would bypass
/// re-encoding, dimension limits, and quota accounting.
pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    // Upload size ceilings are enforced in read_upload (Content-Length
    // precheck + counted streaming read), replacing axum's body limit.
    cfg.service(web::resource("/assets").route(web::get().to_with_state(assets_page)));
    cfg.service(web::resource("/api/assets").route(web::get().to_with_state(list)));
    cfg.service(web::resource("/api/assets/upload").route(web::post().to_with_state(upload)));
    cfg.service(
        web::resource("/api/upload-thumbnail").route(web::post().to_with_state(upload_thumbnail)),
    );
    cfg.service(web::resource("/api/assets/{id}").route(web::delete().to_with_state(destroy)));
    cfg.service(web::resource("/media/{key:.*}").route(web::get().to_with_state(proxy)));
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

fn s3_or_503(s: &WorkerState) -> Result<S3, HttpResponse> {
    S3::from_config(&s.cfg).ok_or_else(|| {
        json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "media storage is not configured",
        )
    })
}

const MAX_BYTES: usize = 10 * 1024 * 1024;

/// Decode ceilings: checked from the header BEFORE any pixel is decoded
/// (a tiny compressed file must not be able to claim a giant canvas),
/// then enforced again by the decoder's own allocation budget.
const MAX_DIMENSION: u32 = 12_000;
const MAX_PIXELS: u64 = 50_000_000;
const MAX_ALLOC: u64 = 256 * 1024 * 1024;
/// One decode at a time on the (typically 2-vCPU) host; a second
/// concurrent upload fails fast with 429 instead of queueing into RAM.
const PROCESS_TIMEOUT: Duration = Duration::from_secs(15);

/// Quota gate (0 = unlimited per dimension; admins bypass). `new_size`
/// is the about-to-be-stored post-process size.
fn quota_exceeded(count: i64, total: i64, new_size: i64, s: &WorkerState, is_admin: bool) -> bool {
    if is_admin {
        return false;
    }
    let max_count = s.cfg.asset_max_count_per_user;
    let max_bytes = s.cfg.asset_max_bytes_per_user;
    (max_count > 0 && count >= max_count)
        || (max_bytes > 0 && total.saturating_add(new_size.max(0)) > max_bytes)
}

fn usage_exceeded(s: &WorkerState, user_id: i64, new_size: i64, is_admin: bool) -> bool {
    let (count, total) = s.read(|c| db::assets::usage(c, user_id)).unwrap_or((0, 0));
    quota_exceeded(count, total, new_size, s, is_admin)
}

/// Decode+re-encode off the async reactor, single-flight, time-boxed.
/// Busy → 429 (fail fast, no queue); timeout → 408 (the blocking slot
/// stays occupied until the decoder actually returns, so a hung decode
/// cannot be amplified by abandoning it).
async fn process_image_bounded(
    s: &WorkerState,
    bytes: Vec<u8>,
    cover: Option<(u32, u32)>,
    format: AssetFormat,
) -> Result<Vec<u8>, (StatusCode, String)> {
    let permit = s
        .decode_semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                "image processing busy, try again in a moment".to_string(),
            )
        })?;
    let joined = tokio::time::timeout(
        PROCESS_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            let r = process_image(&bytes, cover, format);
            drop(permit);
            r
        }),
    )
    .await;
    match joined {
        Err(_) => Err((
            StatusCode::REQUEST_TIMEOUT,
            "image processing timed out".to_string(),
        )),
        Ok(Err(_)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "image processing failed".to_string(),
        )),
        Ok(Ok(r)) => r.map_err(|e| (StatusCode::BAD_REQUEST, e)),
    }
}

fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut out: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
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
async fn read_upload(
    mut mp: ntex_multipart::Multipart,
    content_len: Option<u64>,
) -> Result<(String, Vec<u8>), (StatusCode, String)> {
    if content_len.is_some_and(|n| n > (MAX_BYTES + 1024 * 1024) as u64) {
        return Err((
            StatusCode::BAD_REQUEST,
            "file too large (max 10MB)".to_string(),
        ));
    }
    while let Some(mut field) = mp
        .try_next()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        if field.name() != Some("file") {
            continue;
        }
        let name = sanitize_filename(
            field
                .content_disposition()
                .and_then(|cd| cd.get_filename())
                .unwrap_or("upload"),
        );
        // Counted streaming read: never trust Content-Length (absent on
        // chunked uploads) and never buffer unbounded. Aborts the moment
        // the cap is crossed.
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = field
            .try_next()
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
        {
            if bytes.len() + chunk.len() > MAX_BYTES {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "file too large (max 10MB)".to_string(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "empty file".to_string()));
        }
        return Ok((name, bytes));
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

/// Re-encode target for processed uploads: content images go out as
/// lossy WebP (smaller at equal visual quality, alpha preserved);
/// thumbnails stay JPEG (the documented-safe `og:image` format).
#[derive(Clone, Copy)]
enum AssetFormat {
    Jpeg(u8),
    Webp(u8),
}

fn encode_webp(img: &image::DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    // webp::Encoder::from_image accepts only Rgb8/Rgba8 — normalize,
    // keeping alpha when the source has any.
    let owned = if img.color().has_alpha() {
        image::DynamicImage::ImageRgba8(img.to_rgba8())
    } else {
        image::DynamicImage::ImageRgb8(img.to_rgb8())
    };
    let enc = webp::Encoder::from_image(&owned).map_err(|e| format!("webp encode failed: {e}"))?;
    Ok(enc.encode(f32::from(quality)).to_vec())
}

fn process_image(
    bytes: &[u8],
    cover: Option<(u32, u32)>,
    format: AssetFormat,
) -> Result<Vec<u8>, String> {
    use image::ImageFormat;
    let fmt = image::guess_format(bytes).map_err(|_| "unsupported image format".to_string())?;
    match fmt {
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP => {}
        _ => return Err("unsupported image format (jpeg/png/gif/webp only)".to_string()),
    }
    // Header-only dimension gate BEFORE decode: rejects decompression
    // bombs (tiny file, giant claimed canvas) without allocating pixels.
    let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt)
        .into_dimensions()
        .map_err(|_| "could not read image dimensions".to_string())?;
    if w > MAX_DIMENSION || h > MAX_DIMENSION || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err("image dimensions too large (max 50 megapixels)".to_string());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC);
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|_| "could not decode image".to_string())?;
    let img = match cover {
        Some((w, h)) => img.resize_to_fill(w, h, image::imageops::FilterType::Triangle),
        None => img.resize(1200, 1200, image::imageops::FilterType::Triangle),
    };
    match format {
        AssetFormat::Jpeg(quality) => {
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
                .encode_image(&img)
                .map_err(|e| format!("jpeg encode failed: {e}"))?;
            Ok(out)
        }
        AssetFormat::Webp(quality) => encode_webp(&img, quality),
    }
}

fn proxy_url(s: &WorkerState, key: &str) -> String {
    format!(
        "{}/media/{}",
        s.cfg.base_url.trim_end_matches('/'),
        key.trim_start_matches('/')
    )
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

fn view_of(s: &WorkerState, a: &db::assets::AssetRow) -> AssetView {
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

async fn upload(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    mp: ntex_multipart::Multipart,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let headers = req.headers().clone();
    // LOGIN-ONLY: anon never reaches the body read or the decoder.
    let Some(u) = ctx.user.as_ref() else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let (user_id, is_admin) = (u.id, u.is_admin());
    if !s
        .upload_limit
        .allow(user_id, s.cfg.asset_upload_rate_per_minute, is_admin)
    {
        return json_err(StatusCode::TOO_MANY_REQUESTS, "too many uploads, slow down");
    }
    // Cheap precheck (count at cap): skip the decode entirely for a
    // user who is already full. Byte-exact quota is re-checked after
    // processing, authoritatively inside the write transaction below.
    if usage_exceeded(s, user_id, 0, is_admin) {
        return json_err(StatusCode::PAYLOAD_TOO_LARGE, "asset quota exceeded");
    }
    let Ok(store) = s3_or_503(s) else {
        return json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "media storage is not configured",
        );
    };
    let len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let (name, bytes) = match read_upload(mp, len).await {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m),
    };
    let out = match process_image_bounded(s, bytes, None, AssetFormat::Webp(80)).await {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m),
    };
    let size = out.len() as i64;
    if usage_exceeded(s, user_id, size, is_admin) {
        return json_err(StatusCode::PAYLOAD_TOO_LARGE, "asset quota exceeded");
    }
    let id = new_ulid();
    let key = format!("assets/{id}.webp");
    if store.put(&key, out.clone(), "image/webp").await.is_err() {
        return json_err(StatusCode::BAD_GATEWAY, "upload to storage failed");
    }
    let url = proxy_url(s, &key);
    let pool = s.pool.clone();
    let (iid, iname, iurl, ikey) = (id.clone(), name.clone(), url.clone(), key.clone());
    let (max_count, max_bytes) = (
        s.cfg.asset_max_count_per_user,
        s.cfg.asset_max_bytes_per_user,
    );
    // Authoritative quota re-check inside the single-writer transaction
    // (race-free against concurrent uploads); the S3 object is removed
    // again if the insert is refused for any reason.
    let saved = db::write(&pool, move |c| {
        let (count, total) = db::assets::usage(c, user_id)?;
        let over = !is_admin
            && ((max_count > 0 && count >= max_count)
                || (max_bytes > 0 && total.saturating_add(size) > max_bytes));
        if over {
            return Ok::<_, rusqlite::Error>(None);
        }
        db::assets::create(
            c,
            &iid,
            user_id,
            "image",
            &iurl,
            "image/webp",
            &iname,
            size,
            &ikey,
        )?;
        db::assets::get_owned(c, &iid, user_id)
    })
    .await
    .unwrap_or(None);
    let Some(row) = saved else {
        let _ = store.delete(&key).await;
        if usage_exceeded(s, user_id, size, is_admin) {
            return json_err(StatusCode::PAYLOAD_TOO_LARGE, "asset quota exceeded");
        }
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to save asset");
    };
    json_ok(
        serde_json::json!({"success": true, "asset": serde_json::to_value(view_of(s, &row)).unwrap()}),
    )
}

async fn upload_thumbnail(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    mp: ntex_multipart::Multipart,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let headers = req.headers().clone();
    // LOGIN-ONLY, same gates as /api/assets/upload.
    let Some(u) = ctx.user.as_ref() else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let (user_id, is_admin) = (u.id, u.is_admin());
    if !s
        .upload_limit
        .allow(user_id, s.cfg.asset_upload_rate_per_minute, is_admin)
    {
        return json_err(StatusCode::TOO_MANY_REQUESTS, "too many uploads, slow down");
    }
    if usage_exceeded(s, user_id, 0, is_admin) {
        return json_err(StatusCode::PAYLOAD_TOO_LARGE, "asset quota exceeded");
    }
    let Ok(store) = s3_or_503(s) else {
        return json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "media storage is not configured",
        );
    };
    let len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let (name, bytes) = match read_upload(mp, len).await {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m),
    };
    let out = match process_image_bounded(s, bytes, Some((1200, 630)), AssetFormat::Jpeg(85)).await
    {
        Ok(v) => v,
        Err((st, m)) => return json_err(st, &m),
    };
    let size = out.len() as i64;
    if usage_exceeded(s, user_id, size, is_admin) {
        return json_err(StatusCode::PAYLOAD_TOO_LARGE, "asset quota exceeded");
    }
    let id = new_ulid();
    let key = format!("thumbnails/{id}.jpg");
    if store.put(&key, out.clone(), "image/jpeg").await.is_err() {
        return json_err(StatusCode::BAD_GATEWAY, "upload to storage failed");
    }
    let url = proxy_url(s, &key);
    let pool = s.pool.clone();
    let (iid, iname, iurl, ikey) = (id.clone(), name.clone(), url.clone(), key.clone());
    let (max_count, max_bytes) = (
        s.cfg.asset_max_count_per_user,
        s.cfg.asset_max_bytes_per_user,
    );
    // RECORDED (type='thumbnail'): counts against quota and can be
    // swept/taken down like any asset, instead of orphaning forever.
    // Excluded from the library listing by db::assets::list_by_user.
    let saved = db::write(&pool, move |c| {
        let (count, total) = db::assets::usage(c, user_id)?;
        let over = !is_admin
            && ((max_count > 0 && count >= max_count)
                || (max_bytes > 0 && total.saturating_add(size) > max_bytes));
        if over {
            return Ok::<_, rusqlite::Error>(false);
        }
        db::assets::create(
            c,
            &iid,
            user_id,
            "thumbnail",
            &iurl,
            "image/jpeg",
            &iname,
            size,
            &ikey,
        )?;
        Ok::<_, rusqlite::Error>(true)
    })
    .await
    .unwrap_or(false);
    if !saved {
        let _ = store.delete(&key).await;
        if usage_exceeded(s, user_id, size, is_admin) {
            return json_err(StatusCode::PAYLOAD_TOO_LARGE, "asset quota exceeded");
        }
        return json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to save thumbnail",
        );
    }
    json_ok(serde_json::json!({"success": true, "url": url}))
}

async fn list(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let rows = s
        .read(move |c| db::assets::list_by_user(c, user_id))
        .unwrap_or_default();
    let assets: Vec<AssetView> = rows.iter().map(|a| view_of(s, a)).collect();
    json_ok(serde_json::json!({"success": true, "assets": assets}))
}

async fn destroy(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    id: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let id = id.into_inner();
    let Ok(user_id) = uid(&ctx) else {
        return json_err(StatusCode::UNAUTHORIZED, "authentication required");
    };
    let pool = s.pool.clone();
    let iid = id.clone();
    let key = db::write(&pool, move |c| db::assets::delete_owned(c, &iid, user_id))
        .await
        .unwrap_or(None);
    let Some(k) = key else {
        return json_err(StatusCode::NOT_FOUND, "asset not found");
    };
    // S3 delete is best-effort (row is already gone).
    if let Some(store) = S3::from_config(&s.cfg) {
        let _ = store.delete(&k).await;
    }
    json_ok(serde_json::json!({"success": true}))
}

/// The ONLY keys the proxy will ever serve: server-minted ULID JPEGs
/// and legacy WebPs under assets/ or thumbnails/. Anything else — a
/// planted .html, a filename-key from the removed presigned endpoint,
/// traversal, nested paths — is a 404 before storage is even contacted.
fn valid_media_key(key: &str) -> bool {
    let Some(stem) = key
        .strip_prefix("assets/")
        .or_else(|| key.strip_prefix("thumbnails/"))
        .and_then(|rest| {
            rest.strip_suffix(".jpg")
                .or_else(|| rest.strip_suffix(".webp"))
        })
    else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Public object proxy with immutable 1y cache (mirrors v2 ProxyAsset).
/// Hardened serve path: key allowlist above, Content-Type derived from
/// the allowlisted extension (stored S3 metadata — attacker-controllable
/// via direct PUT in the old design — is never trusted), and a sandbox CSP so even
/// a sniffed HTML/SVG payload cannot script in our origin. `x-skip-csp`
/// tells the security middleware to keep this response's own CSP
/// instead of overwriting it (the header itself is stripped there).
async fn proxy(s: &WorkerState, _: (), key: web::types::Path<String>) -> HttpResponse {
    let key = key.into_inner();
    let Some(store) = S3::from_config(&s.cfg) else {
        return super::text_status(StatusCode::NOT_FOUND, "not found");
    };
    if !valid_media_key(&key) {
        return super::text_status(StatusCode::NOT_FOUND, "not found");
    }
    // valid_media_key guarantees .jpg or .webp here.
    let content_type = if key.ends_with(".webp") {
        "image/webp"
    } else {
        "image/jpeg"
    };
    match store.get(&key).await {
        Ok((bytes, _stored_ct)) => HttpResponse::Ok()
            .content_type(content_type)
            .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
            .header(header::CONTENT_SECURITY_POLICY, "sandbox")
            .header("x-skip-csp", "1")
            .body(bytes),
        Err(e) if e.contains("too large") => {
            super::text_status(StatusCode::PAYLOAD_TOO_LARGE, "payload too large")
        }
        Err(_) => super::text_status(StatusCode::NOT_FOUND, "not found"),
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

async fn assets_page(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let user_id = ctx.user.as_ref().map(|u| u.id).unwrap();
    let rows = s
        .read(move |c| db::assets::list_by_user(c, user_id))
        .unwrap_or_default();
    let items: Vec<templates::AssetItem> = rows
        .iter()
        .map(|a| templates::AssetItem {
            id: a.id.clone(),
            url: proxy_url(s, &a.s3_key),
            name: a.name.clone(),
            mime_type: a.mime_type.clone(),
            size_fmt: fmt_size(a.size),
            created_fmt: templates::fmt_date(&a.created_at),
            search_text: format!("{} {}", a.name.to_lowercase(), a.mime_type.to_lowercase()),
        })
        .collect();
    let has = !items.is_empty();
    let body = templates::s(templates::AssetsT {
        items,
        has_assets: has,
    });
    html(templates::slug_page_with_title(
        &ctx.csrf,
        "Assets — SlugPost",
        super::posts::slug_user(&ctx),
        "assets",
        body,
    ))
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use super::{process_image, quota_exceeded, valid_media_key, AssetFormat};
    use ntex::http::StatusCode;
    use std::sync::Arc;

    /// Blank Wasabi keys so tests never touch the real bucket even when
    /// the developer .env has them set (test_with loads real env).
    async fn hermetic(t: &mut testsupport::T) {
        let mut cfg = (*t.state.cfg).clone();
        cfg.wasabi_access_key = String::new();
        cfg.wasabi_secret_key = String::new();
        cfg.wasabi_bucket = String::new();
        cfg.wasabi_endpoint = String::new();
        t.state.cfg = Arc::new(cfg);
        t.app = testsupport::build_test_app(t.state.clone()).await;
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
    fn image_processing_formats_by_target() {
        // Content: lossy WebP (RIFF/WEBP), still capped at 1200px.
        let out = process_image(&red_png(), None, AssetFormat::Webp(80)).unwrap();
        assert!(
            &out[0..4] == b"RIFF" && &out[8..12] == b"WEBP",
            "must be WebP"
        );
        let img = image::load_from_memory(&out).unwrap();
        assert!(img.width() <= 1200 && img.height() <= 1200);
        // Thumbnail: JPEG cover crop (og:image-safe format).
        let thumb = process_image(&red_png(), Some((1200, 630)), AssetFormat::Jpeg(85)).unwrap();
        assert!(
            thumb.starts_with(&[0xFF, 0xD8, 0xFF]),
            "thumbnail must be JPEG"
        );
        let img = image::load_from_memory(&thumb).unwrap();
        assert_eq!((img.width(), img.height()), (1200, 630));
        assert!(process_image(b"not an image", None, AssetFormat::Webp(80)).is_err());
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// A valid PNG whose IHDR claims a giant canvas (decompression
    /// bomb): the header gate must reject it before any decode.
    fn bomb_png(w: u32, h: u32) -> Vec<u8> {
        let mut b = red_png();
        assert_eq!(&b[12..16], b"IHDR");
        b[16..20].copy_from_slice(&w.to_be_bytes());
        b[20..24].copy_from_slice(&h.to_be_bytes());
        let crc = crc32(&b[12..29]);
        b[29..33].copy_from_slice(&crc.to_be_bytes());
        b
    }

    #[test]
    fn decode_gates() {
        // Dimension bomb rejected by the header gate.
        let err =
            process_image(&bomb_png(20_000, 20_000), None, AssetFormat::Webp(80)).unwrap_err();
        assert!(err.contains("50 megapixels"), "{err}");
        // Pixel-count bomb under the per-side cap but over 50MP total.
        let err = process_image(&bomb_png(8_000, 8_000), None, AssetFormat::Webp(80)).unwrap_err();
        assert!(err.contains("50 megapixels"), "{err}");
    }

    #[test]
    fn all_formats_reencode_to_webp() {
        use image::ImageEncoder;
        let raw = || {
            let rgb = image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]));
            (rgb.into_raw(), image::ExtendedColorType::Rgb8)
        };
        let mut jpeg = Vec::new();
        let (r, ct) = raw();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .write_image(&r, 8, 8, ct)
            .unwrap();
        let mut gif = Vec::new();
        let (r, ct) = raw();
        image::codecs::gif::GifEncoder::new(&mut gif)
            .write_image(&r, 8, 8, ct)
            .unwrap();
        let mut webp = Vec::new();
        let (r, ct) = raw();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .write_image(&r, 8, 8, ct)
            .unwrap();
        for (name, bytes) in [
            ("jpeg", jpeg),
            ("png", red_png()),
            ("gif", gif),
            ("webp", webp),
        ] {
            let out = process_image(&bytes, None, AssetFormat::Webp(80))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(
                &out[0..4] == b"RIFF" && &out[8..12] == b"WEBP",
                "{name} must re-encode to WebP"
            );
        }
    }

    #[test]
    fn proxy_key_allowlist() {
        assert!(valid_media_key("assets/01JABCDEFGHIJKLMNOPQRSTUV.jpg"));
        assert!(valid_media_key("thumbnails/01JABC.jpg"));
        assert!(valid_media_key("assets/my-photo_1.jpg"));
        assert!(valid_media_key(
            "assets/019e63d5-0a8a-789e-8718-e80e330772a6.webp"
        ));
        assert!(valid_media_key("thumbnails/01JABC.webp"));
        assert!(!valid_media_key("assets/evil.html"));
        assert!(!valid_media_key("assets/photo.png"));
        assert!(!valid_media_key("assets/../secret.jpg"));
        assert!(!valid_media_key("assets/sub/dir.jpg"));
        assert!(!valid_media_key("other/x.jpg"));
        assert!(!valid_media_key("assets/.jpg"));
        assert!(!valid_media_key("assets/.webp"));
        assert!(!valid_media_key("assets/x.jpg/extra"));
        assert!(!valid_media_key(""));
    }

    #[test]
    fn sanitize_names() {
        assert_eq!(super::sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(super::sanitize_filename(""), "upload");
        assert_eq!(super::sanitize_filename("a b.png"), "a_b.png");
    }

    #[ntex::test]
    async fn pages_require_auth_and_api_guards() {
        let mut t = testsupport::T::new(true).await;
        let (s, h, _) = t.get_full("/assets").await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get("location").unwrap(), "/login");
        let (s, _, _) = t
            .post_multipart("/api/assets/upload", "a.png", "image/png", &red_png())
            .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // Thumbnail upload is login-only too; anon gets nothing.
        let (s, _, _) = t
            .post_multipart("/api/upload-thumbnail", "a.png", "image/png", &red_png())
            .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, b) = t.get_json("/api/assets").await;
        assert!(
            s == StatusCode::UNAUTHORIZED && b.contains("authentication required"),
            "{b}"
        );
        let (s, _) = t.get("/media/assets/x.jpg").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // The presigned-URL surface is gone entirely (anon or not).
        let (s, _, _) = t
            .post_json(
                "/api/s3/signed-url",
                r#"{"filename":"a.jpg","contentType":"image/jpeg"}"#,
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = t.get("/api/s3/health").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[ntex::test]
    async fn unconfigured_s3_is_503() {
        let mut t = testsupport::T::login("m@t.id").await;
        hermetic(&mut t).await;
        let (s, _, b) = t
            .post_multipart("/api/assets/upload", "a.png", "image/png", &red_png())
            .await;
        assert!(
            s == StatusCode::SERVICE_UNAVAILABLE && b.contains("not configured"),
            "{b}"
        );
        let (s, _, b) = t
            .post_multipart("/api/upload-thumbnail", "a.png", "image/png", &red_png())
            .await;
        assert!(
            s == StatusCode::SERVICE_UNAVAILABLE && b.contains("not configured"),
            "{b}"
        );
        let (s, _) = t.get("/media/assets/x.jpg").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Removed endpoints stay gone even for a logged-in user.
        let (s, _, _) = t
            .post_json(
                "/api/s3/signed-url",
                r#"{"filename":"a.jpg","contentType":"image/jpeg"}"#,
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = t.get("/api/s3/public-url/assets/x.jpg").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, b) = t.get("/assets").await;
        assert!(s == StatusCode::OK && b.contains("No images yet"), "{b}");
        let (s, b) = t.get_json("/api/assets").await;
        assert!(s == StatusCode::OK && b.contains("\"assets\":[]"), "{b}");
    }

    #[ntex::test]
    async fn quota_gate() {
        let mut t = testsupport::T::login("q@t.id").await;
        let mut cfg = (*t.state.cfg).clone();
        cfg.asset_max_count_per_user = 2;
        cfg.asset_max_bytes_per_user = 1000;
        t.state.cfg = Arc::new(cfg);
        assert!(
            quota_exceeded(
                2,
                0,
                1,
                &crate::handler::WorkerState::new(std::sync::Arc::new(t.state.clone())),
                false
            ),
            "count at cap"
        );
        assert!(!quota_exceeded(
            1,
            0,
            1,
            &crate::handler::WorkerState::new(std::sync::Arc::new(t.state.clone())),
            false
        ));
        assert!(
            quota_exceeded(
                0,
                1000,
                1,
                &crate::handler::WorkerState::new(std::sync::Arc::new(t.state.clone())),
                false
            ),
            "bytes at cap"
        );
        assert!(
            !quota_exceeded(
                0,
                999,
                1,
                &crate::handler::WorkerState::new(std::sync::Arc::new(t.state.clone())),
                false
            ),
            "exactly at cap fits"
        );
        assert!(
            quota_exceeded(
                0,
                999,
                2,
                &crate::handler::WorkerState::new(std::sync::Arc::new(t.state.clone())),
                false
            ),
            "over by one"
        );
        assert!(
            !quota_exceeded(
                99,
                999_999,
                1,
                &crate::handler::WorkerState::new(std::sync::Arc::new(t.state.clone())),
                true
            ),
            "admin bypasses"
        );
        // A full-quota user is refused before storage is even consulted
        // (hermetic 503 would otherwise mask the 413).
        hermetic(&mut t).await;
        let mut cfg = (*t.state.cfg).clone();
        cfg.asset_max_count_per_user = 2;
        cfg.asset_max_bytes_per_user = 1000;
        t.state.cfg = Arc::new(cfg);
        t.app = testsupport::build_test_app(t.state.clone()).await;
        let uid: i64 = testsupport::q(&t.state, "SELECT id FROM users WHERE email='q@t.id'").await;
        let pool = t.state.pool.clone();
        crate::db::write(&pool, move |c| {
            crate::db::assets::create(
                c,
                "01Q1",
                uid,
                "image",
                "/media/q",
                "image/jpeg",
                "q.jpg",
                10,
                "assets/q.jpg",
            )?;
            crate::db::assets::create(
                c,
                "01Q2",
                uid,
                "image",
                "/media/q2",
                "image/jpeg",
                "q2.jpg",
                10,
                "assets/q2.jpg",
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _, b) = t
            .post_multipart("/api/assets/upload", "a.png", "image/png", &red_png())
            .await;
        assert!(
            s == StatusCode::PAYLOAD_TOO_LARGE && b.contains("quota"),
            "{s} {b}"
        );
    }

    #[ntex::test]
    async fn delete_unknown_is_404() {
        let mut t = testsupport::T::login("md@t.id").await;
        hermetic(&mut t).await;
        let (s, _, b) = t.delete("/api/assets/01NOPE").await;
        assert!(s == StatusCode::NOT_FOUND && b.contains("not found"), "{b}");
    }
}
