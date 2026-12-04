//! Shared test harness (mirrors slugpost Go's newTestApp + postForm/get).
use std::collections::HashMap;

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
};
use tower::ServiceExt;

use super::AppState;

pub struct T {
    pub app: Router,
    pub state: AppState,
    _tmp: tempfile::TempDir,
    jar: HashMap<String, String>,
}

fn set_cookies(jar: &mut HashMap<String, String>, headers: &HeaderMap) {
    for v in headers.get_all(header::SET_COOKIE) {
        if let Ok(s) = v.to_str() {
            if let Some((kv, _)) = s.split_once(';') {
                if let Some((k, val)) = kv.split_once('=') {
                    if s.contains("Max-Age=0") {
                        jar.remove(k.trim());
                    } else {
                        jar.insert(k.trim().to_string(), val.to_string());
                    }
                }
            }
        }
    }
}

impl T {
    pub fn new(verify: bool) -> Self {
        let (state, tmp) = AppState::test_with(verify);
        let app = super::router(state.clone());
        Self { app, state, _tmp: tmp, jar: HashMap::new() }
    }

    fn jar_header(&self) -> Option<HeaderValue> {
        if self.jar.is_empty() {
            return None;
        }
        let s = self.jar.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
        s.parse().ok()
    }

    async fn call(&mut self, method: &str, uri: &str, form: Option<&str>, hx: bool, accept_json: bool) -> (StatusCode, HeaderMap, String) {
        let mut b = Request::builder().uri(uri).method(method);
        if let Some(h) = self.jar_header() {
            b = b.header(header::COOKIE, h);
        }
        if hx {
            b = b.header("hx-request", "true");
        }
        if accept_json {
            b = b.header(header::ACCEPT, "application/json");
        }
        let body = if let Some(f) = form {
            b = b.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            Body::from(f.to_string())
        } else {
            Body::empty()
        };
        let resp = self.app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        set_cookies(&mut self.jar, &headers);
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    pub async fn get(&mut self, uri: &str) -> (StatusCode, String) {
        let (s, _, b) = self.call("GET", uri, None, false, false).await;
        (s, b)
    }

    pub async fn get_full(&mut self, uri: &str) -> (StatusCode, HeaderMap, String) {
        self.call("GET", uri, None, false, false).await
    }

    /// GET with an explicit Host header (custom-domain gate tests).
    pub async fn get_host(&mut self, uri: &str, host: &str) -> (StatusCode, HeaderMap, String) {
        let mut b = Request::builder().uri(uri).method("GET");
        if let Some(h) = self.jar_header() {
            b = b.header(header::COOKIE, h);
        }
        b = b.header(header::HOST, host);
        let resp = self.app.clone().oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        set_cookies(&mut self.jar, &headers);
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    pub async fn post(&mut self, uri: &str, form: &str) -> (StatusCode, HeaderMap, String) {
        self.call("POST", uri, Some(form), false, false).await
    }

    pub async fn get_json(&mut self, uri: &str) -> (StatusCode, String) {
        let (s, _, b) = self.call("GET", uri, None, false, true).await;
        (s, b)
    }

    /// Raw JSON PUT (used by small REST-ish endpoints).
    pub async fn put_json(&mut self, uri: &str, body: &str) -> (StatusCode, HeaderMap, String) {
        let mut b = Request::builder().uri(uri).method("PUT");
        if let Some(h) = self.jar_header() {
            b = b.header(header::COOKIE, h);
        }
        b = b.header(header::CONTENT_TYPE, "application/json");
        let resp = self.app.clone().oneshot(b.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        set_cookies(&mut self.jar, &headers);
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }
    pub async fn post_json(&mut self, uri: &str, body: &str) -> (StatusCode, HeaderMap, String) {        let mut b = Request::builder().uri(uri).method("POST");
        if let Some(h) = self.jar_header() {
            b = b.header(header::COOKIE, h);
        }
        b = b.header(header::CONTENT_TYPE, "application/json");
        let resp = self.app.clone().oneshot(b.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        set_cookies(&mut self.jar, &headers);
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Raw multipart file upload (single `file` field).
    pub async fn post_multipart(
        &mut self,
        uri: &str,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> (StatusCode, HeaderMap, String) {
        let boundary = "TESTBOUNDARY42";
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut b = Request::builder().uri(uri).method("POST");
        if let Some(h) = self.jar_header() {
            b = b.header(header::COOKIE, h);
        }
        b = b.header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"));
        let resp = self.app.clone().oneshot(b.body(Body::from(body)).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        set_cookies(&mut self.jar, &headers);
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    pub async fn delete(&mut self, uri: &str) -> (StatusCode, HeaderMap, String) {
        let mut b = Request::builder().uri(uri).method("DELETE");
        if let Some(h) = self.jar_header() {
            b = b.header(header::COOKIE, h);
        }
        let resp = self.app.clone().oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        set_cookies(&mut self.jar, &headers);
        let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Register + verify + login (mirror loginTestUser).
    pub async fn login(email: &str) -> Self {
        let mut t = Self::new(true);
        let (s, _, _) = t.post("/register", &format!("email={email}&password=password123")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (raw, hash) = crate::auth::token::new_token();
        let pool = t.state.pool.clone();
        let email2 = email.to_string();
        crate::db::blocking(&pool, move |c| {
            let uid: i64 = c.query_row("SELECT id FROM users WHERE email=?", [email2], |r| r.get(0))?;
            crate::db::resets::create_verification(c, &hash, uid)?;
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
        let (s, _) = t.get(&format!("/verify?token={raw}")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (s, h, _) = t.post("/login", &format!("email={email}&password=password123")).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert_eq!(h.get(header::LOCATION).unwrap(), "/");
        t
    }

    pub fn anon(state: &AppState) -> Self {
        let app = super::router(state.clone());
        // dummy temp dir: state owns the DB; AppState does not hold the dir
        Self { app, state: state.clone(), _tmp: tempfile::tempdir().unwrap(), jar: HashMap::new() }
    }
}

/// Scalar query helper for DB assertions.
pub async fn q<T>(state: &AppState, sql: &str) -> T
where
    T: rusqlite::types::FromSql + Send + 'static,
{
    let pool = state.pool.clone();
    let sql = sql.to_string();
    crate::db::blocking(&pool, move |c| c.query_row(&sql, [], |r| r.get(0))).await.unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_cookies_sets_and_removes() {
        let mut jar = HashMap::new();
        jar.insert("slugpost_session".to_string(), "abc".to_string());
        jar.insert("other".to_string(), "1".to_string());
        // Max-Age=0 removes the cookie, others are untouched.
        let mut headers = HeaderMap::new();
        headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str("slugpost_session=; Path=/; Max-Age=0").unwrap(),
        );
        set_cookies(&mut jar, &headers);
        assert!(!jar.contains_key("slugpost_session"));
        assert_eq!(jar.get("other").unwrap(), "1");
        // Plain Set-Cookie (re)stores the value.
        let mut headers = HeaderMap::new();
        headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str("slugpost_session=xyz; Path=/; HttpOnly").unwrap(),
        );
        set_cookies(&mut jar, &headers);
        assert_eq!(jar.get("slugpost_session").unwrap(), "xyz");
        // Malformed values are ignored without panicking.
        let mut headers = HeaderMap::new();
        headers.append(header::SET_COOKIE, HeaderValue::from_str("no-equals-here").unwrap());
        set_cookies(&mut jar, &headers);
        assert_eq!(jar.get("slugpost_session").unwrap(), "xyz");
    }
}
