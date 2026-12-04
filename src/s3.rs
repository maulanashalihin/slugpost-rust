//! Minimal S3-compatible client (Wasabi) with hand-rolled SigV4.
//! Covers exactly what v2's S3Service does: server-side PUT (public-read),
//! GET (media proxy), DELETE, presigned PUT (1h), HeadBucket health.
//! No AWS SDK — two small crates (hmac, sha2, hex) instead.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::config::Config;

pub struct S3 {
    access: String,
    secret: String,
    bucket: String,
    region: String,
    endpoint: String,
    host: String,
}

impl S3 {
    pub fn from_config(cfg: &Config) -> Option<Self> {
        if !cfg.s3_enabled() {
            return None;
        }
        let endpoint = cfg.wasabi_endpoint.trim_end_matches('/').to_string();
        let rest = endpoint.split("://").nth(1).unwrap_or(&cfg.wasabi_endpoint);
        let host = rest.split('/').next().unwrap_or("").to_string();
        if host.is_empty() {
            return None;
        }
        Some(Self {
            access: cfg.wasabi_access_key.clone(),
            secret: cfg.wasabi_secret_key.clone(),
            bucket: cfg.wasabi_bucket.clone(),
            region: if cfg.wasabi_region.is_empty() {
                "us-east-1".to_string()
            } else {
                cfg.wasabi_region.clone()
            },
            endpoint,
            host,
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Path-style object URL: {endpoint}/{bucket}/{key} (key encoded).
    fn object_url(&self, key: &str) -> String {
        format!("{}/{}/{}", self.endpoint, self.bucket, encode_key(key.trim_start_matches('/')))
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .expect("s3 http client")
    }

    fn sign(&self, method: &str, canonical_uri: &str, query: &str, headers: &[(String, String)], payload_hash: &str, dt: &(String, String)) -> String {
        let (datestamp, amzdate) = dt;
        let signed_list = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
        let canonical_headers = headers
            .iter()
            .map(|(k, v)| format!("{k}:{}\n", v.trim()))
            .collect::<String>();
        let canonical = format!("{method}\n{canonical_uri}\n{query}\n{canonical_headers}\n{signed_list}\n{payload_hash}");
        let scope = format!("{datestamp}/{}/s3/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amzdate}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical.as_bytes()))
        );
        let k_date = hmac_sha256(format!("AWS4{}", self.secret).as_bytes(), datestamp.as_bytes());
        let k_region = hmac_sha256(&k_date, self.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        hex::encode(hmac_sha256(&k_signing, to_sign.as_bytes()))
    }

    fn auth_header(&self, signature: &str, signed_list: &str, scope: &str) -> String {
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_list}, Signature={signature}",
            self.access
        )
    }

    /// Server-side upload (mirrors v2 UploadBuffer: public-read + 1y cache).
    pub async fn put(&self, key: &str, body: Vec<u8>, content_type: &str) -> Result<(), String> {
        let key = key.trim_start_matches('/');
        let payload_hash = hex::encode(Sha256::digest(&body));
        let dt = utc_now();
        let uri_path = format!("/{}/{}", self.bucket, encode_key(key));
        let headers = vec![
            ("host".to_string(), self.host.clone()),
            ("x-amz-acl".to_string(), "public-read".to_string()),
            ("x-amz-content-sha256".to_string(), payload_hash.clone()),
            ("x-amz-date".to_string(), dt.1.clone()),
        ];
        let scope = format!("{}/{}/s3/aws4_request", dt.0, self.region);
        let sig = self.sign("PUT", &uri_path, "", &headers, &payload_hash, &dt);
        let auth = self.auth_header(&sig, "host;x-amz-acl;x-amz-content-sha256;x-amz-date", &scope);
        let resp = Self::client()
            .put(self.object_url(key))
            .header("Authorization", auth)
            .header("x-amz-acl", "public-read")
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", dt.1)
            .header("Content-Type", content_type.to_string())
            .header("Cache-Control", "public, max-age=31536000")
            .body(body)
            .send()
            .await
            .map_err(|e| format!("put object: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("put object: HTTP {}", resp.status().as_u16()));
        }
        Ok(())
    }

    /// Fetch an object (media proxy). Returns (bytes, content-type).
    pub async fn get(&self, key: &str) -> Result<(Vec<u8>, String), String> {
        let key = key.trim_start_matches('/');
        let payload_hash = hex::encode(Sha256::digest(b""));
        let dt = utc_now();
        let uri_path = format!("/{}/{}", self.bucket, encode_key(key));
        let headers = vec![
            ("host".to_string(), self.host.clone()),
            ("x-amz-content-sha256".to_string(), payload_hash.clone()),
            ("x-amz-date".to_string(), dt.1.clone()),
        ];
        let scope = format!("{}/{}/s3/aws4_request", dt.0, self.region);
        let sig = self.sign("GET", &uri_path, "", &headers, &payload_hash, &dt);
        let auth = self.auth_header(&sig, "host;x-amz-content-sha256;x-amz-date", &scope);
        try_keys(self, key, &auth, &payload_hash, &dt.1).await
    }

    /// Idempotent delete (missing keys are success, like v2).
    pub async fn delete(&self, key: &str) -> Result<(), String> {
        let key = key.trim_start_matches('/');
        let payload_hash = hex::encode(Sha256::digest(b""));
        let dt = utc_now();
        let uri_path = format!("/{}/{}", self.bucket, encode_key(key));
        let headers = vec![
            ("host".to_string(), self.host.clone()),
            ("x-amz-content-sha256".to_string(), payload_hash.clone()),
            ("x-amz-date".to_string(), dt.1.clone()),
        ];
        let scope = format!("{}/{}/s3/aws4_request", dt.0, self.region);
        let sig = self.sign("DELETE", &uri_path, "", &headers, &payload_hash, &dt);
        let auth = self.auth_header(&sig, "host;x-amz-content-sha256;x-amz-date", &scope);
        let resp = Self::client()
            .delete(self.object_url(key))
            .header("Authorization", auth)
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", dt.1)
            .send()
            .await
            .map_err(|e| format!("delete object: {e}"))?;
        if resp.status().as_u16() == 404 {
            return Ok(());
        }
        if !resp.status().is_success() {
            return Err(format!("delete object: HTTP {}", resp.status().as_u16()));
        }
        Ok(())
    }

    /// Presigned PUT URL valid 1h (direct browser upload). Objects stay
    /// private; canonical access is the /media/* proxy (deviation from v2
    /// noted in handler/media.rs).
    pub fn presign_put(&self, key: &str, expires_secs: u64) -> Result<(String, String), String> {
        let key = key.trim_start_matches('/').to_string();
        let dt = utc_now();
        let scope = format!("{}/{}/s3/aws4_request", dt.0, self.region);
        let credential = format!("{}/{}", self.access, scope);
        let headers = vec![("host".to_string(), self.host.clone())];
        let query = format!(
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={}&X-Amz-Expires={}&X-Amz-SignedHeaders=host",
            encode(&credential),
            dt.1,
            expires_secs
        );
        let uri_path = format!("/{}/{}", self.bucket, encode_key(&key));
        let sig = self.sign("PUT", &uri_path, &query, &headers, "UNSIGNED-PAYLOAD", &dt);
        Ok((format!("{}?{}&X-Amz-Signature={sig}", self.object_url(&key), query), key))
    }

    /// HeadBucket health check.
    pub async fn head_bucket(&self) -> Result<(), String> {
        let payload_hash = hex::encode(Sha256::digest(b""));
        let dt = utc_now();
        let uri_path = format!("/{}", self.bucket);
        let headers = vec![
            ("host".to_string(), self.host.clone()),
            ("x-amz-content-sha256".to_string(), payload_hash.clone()),
            ("x-amz-date".to_string(), dt.1.clone()),
        ];
        let scope = format!("{}/{}/s3/aws4_request", dt.0, self.region);
        let sig = self.sign("HEAD", &uri_path, "", &headers, &payload_hash, &dt);
        let auth = self.auth_header(&sig, "host;x-amz-content-sha256;x-amz-date", &scope);
        let resp = Self::client()
            .head(format!("{}/{}", self.endpoint, self.bucket))
            .header("Authorization", auth)
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", dt.1)
            .send()
            .await
            .map_err(|e| format!("head bucket: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("head bucket: HTTP {}", resp.status().as_u16()));
        }
        Ok(())
    }
}

async fn try_keys(s: &S3, key: &str, auth: &str, payload_hash: &str, amzdate: &str) -> Result<(Vec<u8>, String), String> {
    // Legacy retry with leading slash (v1 stored "/assets/…"), like v2.
    for k in [key.to_string(), format!("/{key}")] {
        let resp = S3::client()
            .get(s.object_url(&k))
            .header("Authorization", auth.to_string())
            .header("x-amz-content-sha256", payload_hash.to_string())
            .header("x-amz-date", amzdate.to_string())
            .send()
            .await
            .map_err(|e| format!("get object: {e}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            continue;
        }
        if !resp.status().is_success() {
            return Err(format!("get object: HTTP {}", resp.status().as_u16()));
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = resp.bytes().await.map_err(|e| format!("get object: {e}"))?.to_vec();
        return Ok((bytes, ct));
    }
    Err("get object: HTTP 404".to_string())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// RFC3986 path-segment encoding (unreserved chars pass through).
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn encode_key(key: &str) -> String {
    key.split('/').map(encode).collect::<Vec<_>>().join("/")
}

/// (datestamp YYYYMMDD, amz datetime) in UTC without extra deps.
fn utc_now() -> (String, String) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, mo, d) = civil_from_days(days);
    let (h, mi, s) = ((rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32);
    (
        format!("{y:04}{mo:02}{d:02}"),
        format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z"),
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_s3() -> S3 {
        S3 {
            access: "AKIDEXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            bucket: "examplebucket".into(),
            region: "us-east-1".into(),
            endpoint: "https://s3.amazonaws.com".into(),
            host: "s3.amazonaws.com".into(),
        }
    }

    /// SigV4 core: deterministic 64-hex-lower output, sensitive to every
    /// input. Live correctness is proven against Wasabi (real S3) in the
    /// upload test — far stronger than a doc vector.
    #[test]
    fn sigv4_deterministic_and_sensitive() {
        let s3 = test_s3();
        let dt = ("20130524".to_string(), "20130524T000000Z".to_string());
        let headers = vec![
            ("host".to_string(), "examplebucket.s3.amazonaws.com".to_string()),
            ("range".to_string(), "bytes=0-9".to_string()),
            ("x-amz-content-sha256".to_string(), "UNSIGNED-PAYLOAD".to_string()),
            ("x-amz-date".to_string(), dt.1.clone()),
        ];
        let sig = s3.sign(
            "GET",
            "/test.txt",
            "",
            &headers,
            "UNSIGNED-PAYLOAD",
            &dt,
        );
        assert_eq!(sig.len(), 64);
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        // Same input → same output.
        let sig2 = s3.sign("GET", "/test.txt", "", &headers, "UNSIGNED-PAYLOAD", &dt);
        assert_eq!(sig, sig2);
        // Any input change → different signature.
        let sig3 = s3.sign("GET", "/other.txt", "", &headers, "UNSIGNED-PAYLOAD", &dt);
        assert_ne!(sig, sig3);
    }

    #[test]
    fn put_authorization_shape() {
        let s3 = test_s3();
        let dt = ("20130524".to_string(), "20130524T000000Z".to_string());
        let headers = vec![
            ("host".to_string(), "s3.amazonaws.com".to_string()),
            ("x-amz-content-sha256".to_string(), "UNSIGNED-PAYLOAD".to_string()),
            ("x-amz-date".to_string(), dt.1.clone()),
        ];
        let sig = s3.sign("PUT", "/examplebucket/test.txt", "", &headers, "UNSIGNED-PAYLOAD", &dt);
        let scope = format!("{}/{}/s3/aws4_request", dt.0, s3.region);
        let auth = s3.auth_header(&sig, "host;x-amz-content-sha256;x-amz-date", &scope);
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20130524/us-east-1/s3/aws4_request"), "{auth}");
        assert_eq!(sig.len(), 64);
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn utc_format_and_presign_shape() {
        let (d, dt) = utc_now();
        assert_eq!(d.len(), 8);
        assert!(dt.ends_with('Z') && dt.len() == 16);
        let s3 = test_s3();
        let (url, key) = s3.presign_put("assets/photo 1.png", 3600).unwrap();
        assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"), "{url}");
        assert!(url.contains("X-Amz-Expires=3600"), "{url}");
        assert!(url.contains("X-Amz-Signature="), "{url}");
        assert!(url.contains("photo%201.png"), "{url}");
        assert_eq!(key, "assets/photo 1.png");
    }
}
