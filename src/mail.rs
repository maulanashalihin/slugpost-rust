use crate::config::Config;

/// Mail drivers: log | resend | cloudflare. Gmail-only deployment: no
/// SMTP (login is Google OAuth, no passwords to reset), so lettre is not
/// a dependency — outbound mail, if ever needed, goes via API drivers.
pub trait Sender: Send + Sync {
    fn send(&self, to: &str, subject: &str, html: &str, text: &str) -> Result<(), String>;
}

pub fn new_sender(cfg: &Config) -> Box<dyn Sender> {
    match cfg.email_driver.as_str() {
        "resend" => Box::new(ResendSender {
            cfg: cfg.clone(),
            endpoint: "https://api.resend.com/emails".to_string(),
        }),
        "cloudflare" => Box::new(CloudflareSender {
            cfg: cfg.clone(),
            endpoint: format!(
                "https://api.cloudflare.com/client/v4/accounts/{}/email/sending/send",
                cfg.cf_account_id
            ),
        }),
        _ => Box::new(LogSender),
    }
}

// --- log ---
struct LogSender;
impl Sender for LogSender {
    fn send(&self, to: &str, subject: &str, _html: &str, text: &str) -> Result<(), String> {
        tracing::info!("[mail:log] to={to} subject={subject}\n{text}");
        Ok(())
    }
}

// --- resend ---
struct ResendSender {
    cfg: Config,
    endpoint: String, // test override (httptest server); default = api.resend.com
}

impl Sender for ResendSender {
    fn send(&self, to: &str, subject: &str, html: &str, text: &str) -> Result<(), String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client
            .post(&self.endpoint)
            .bearer_auth(&self.cfg.resend_key)
            .json(&serde_json::json!({
                "from": self.cfg.from_email, "to": [to],
                "subject": subject, "html": html, "text": text,
            }))
            .send()
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("resend: {}", resp.status()));
        }
        Ok(())
    }
}

// --- cloudflare ---
struct CloudflareSender {
    cfg: Config,
    endpoint: String, // test override; default = api.cloudflare.com
}

impl Sender for CloudflareSender {
    fn send(&self, to: &str, subject: &str, html: &str, text: &str) -> Result<(), String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client
            .post(&self.endpoint)
            .bearer_auth(&self.cfg.cf_token)
            .json(&serde_json::json!({
                "from": self.cfg.from_email, "to": to,
                "subject": subject, "html": html, "text": text,
            }))
            .send()
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("cloudflare: {}", resp.status()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn test_config(driver: &str) -> Config {
        Config {
            port: "0".into(),
            db_path: ":memory:".into(),
            base_url: "http://test".into(),
            env: "dev".into(),
            email_driver: driver.into(),
            from_email: "f@x.id".into(),
            resend_key: "k".into(),
            cf_token: "t".into(),
            cf_account_id: "a".into(),
            google_client_id: "".into(),
            google_client_secret: "".into(),
            require_email_verification: true,
            access_log: crate::config::AccessLogMode::On,
            slow_query_ms: 0,
            db_pool_size: 0,
            enable_json_api: false,
            log_level: "info".into(),
            trust_proxy: false,
            wasabi_access_key: "".into(),
            wasabi_secret_key: "".into(),
            wasabi_bucket: "".into(),
            wasabi_region: "ap-southeast-1".into(),
            wasabi_endpoint: "".into(),
            asset_max_count_per_user: 250,
            asset_max_bytes_per_user: 150 * 1024 * 1024,
            asset_upload_rate_per_minute: 10,
            moderation_api_token: "".into(),
            openrouter_api_key: "".into(),
            openrouter_model: "respan/span-02".into(),
            openrouter_base_url: "http://test".into(),
            opencode_api_key: "".into(),
            opencode_model: "muse-ember-1.1".into(),
            opencode_third_model: "deepseek-v4.1-flash".into(),
            opencode_base_url: "http://test".into(),
            moderate_enable: true,
            cname_target: "cname.slugpost.com".into(),
        }
    }

    #[test]
    fn drivers() {
        // Unknown drivers fall back to the log sender (always Ok).
        let mut c = test_config("bogus");
        c.email_driver = "bogus".into();
        assert!(new_sender(&c).send("a@b.c", "s", "h", "t").is_ok());
    }

    #[test]
    fn new_sender_constructs_every_driver() {
        // Each match arm must build without panicking; log/unknown need no network.
        for driver in ["resend", "cloudflare", "log", "bogus", ""] {
            let sender = new_sender(&test_config(driver));
            if driver == "log" || driver == "bogus" || driver.is_empty() {
                sender.send("a@b.c", "s", "h", "t").unwrap();
            }
        }
    }

    /// Minimal HTTP stub: reads request (headers+body), replies with status.
    fn fake_http(status: u16) -> String {
        let ln = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", ln.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = ln.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            let mut line = String::new();
            loop {
                line.clear();
                r.read_line(&mut line).unwrap();
                let t = line.trim().to_lowercase();
                if let Some(v) = t.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf).unwrap();
            let _ = s.write_all(format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
        });
        //url
        // NOTE: return value below
        #[allow(clippy::useless_conversion)]
        let u: String = url;
        u
    }

    #[test]
    fn resend_ok_and_err() {
        let url = fake_http(202);
        let s = ResendSender { cfg: test_config("resend"), endpoint: url };
        s.send("a@b.c", "s", "<b>h</b>", "t").unwrap();
        let url = fake_http(401);
        let s = ResendSender { cfg: test_config("resend"), endpoint: url };
        assert!(s.send("a@b.c", "s", "h", "t").is_err());
        let s = ResendSender { cfg: test_config("resend"), endpoint: "http://127.0.0.1:1/x".into() };
        assert!(s.send("a@b.c", "s", "h", "t").is_err());
    }

    #[test]
    fn cloudflare_ok_and_err() {
        let url = fake_http(200);
        let s = CloudflareSender { cfg: test_config("cloudflare"), endpoint: url };
        s.send("a@b.c", "s", "<b>h</b>", "t").unwrap();
        let url = fake_http(500);
        let s = CloudflareSender { cfg: test_config("cloudflare"), endpoint: url };
        assert!(s.send("a@b.c", "s", "h", "t").is_err());
        let s = CloudflareSender { cfg: test_config("cloudflare"), endpoint: "http://127.0.0.1:1/x".into() };
        assert!(s.send("a@b.c", "s", "h", "t").is_err());
    }
}
