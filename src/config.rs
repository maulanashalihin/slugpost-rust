use std::env;

/// Per-request access log mode. `errors` keeps prod quiet behind a proxy
/// while failures (4xx/5xx) stay visible. Old boolean values keep working
/// (`1/true/yes/on` → On, anything else non-empty → Off), so pre-tri-state
/// `.env` files (and the Go port, which only knows on/off) degrade to Off
/// instead of breaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessLogMode {
    On,
    Off,
    Errors,
}

impl AccessLogMode {
    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().trim() {
            "errors" | "error" => Self::Errors,
            "1" | "true" | "yes" | "on" => Self::On,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone)]
// allow(dead_code): email fields are used in phases 3-4 (mail + verify).
#[allow(dead_code)]
pub struct Config {
    pub port: String,
    pub db_path: String,
    pub base_url: String,
    pub env: String,
    pub email_driver: String,
    pub from_email: String,
    pub resend_key: String,
    pub cf_token: String,
    pub cf_account_id: String,
    /// Google OAuth (optional — login button hidden when unset).
    /// Both or none: half-configured OAuth can never complete.
    pub google_client_id: String,
    pub google_client_secret: String,
    pub require_email_verification: bool,
    /// Per-request access log. Default on (Rails/Laravel behavior);
    /// `false` = silence, `errors` = only 4xx/5xx (quiet prod behind a proxy).
    pub access_log: AccessLogMode,
    /// Log DB queries slower than this (ms). 0 = off.
    /// `SLOW_QUERY_MS=100` is a sane prod default; dev stays quiet.
    /// All DB access funnels through `db::blocking()` (reads) or
    /// `db::write()` (writes, single writer thread), which do the timing.
    pub slow_query_ms: i64,
    /// Read-pool size (`DB_POOL_SIZE`). 0 = automatic: one connection per
    /// logical CPU (see `db::default_pool_size()`) — a 2-vCPU prod box gets
    /// 2 readers, not 10 idle connections fighting over one lock. Set
    /// explicitly only to overrule the default.
    pub db_pool_size: i64,
    /// Serve JSON when `Accept: application/json` on list pages
    /// Same handlers, no extra routes.
    /// `ENABLE_JSON_API=true` opts in (default off: HTML-first starter).
    pub enable_json_api: bool,
    /// Tracing verbosity (`error|warn|info|debug|trace`, full EnvFilter
    /// directives allowed, e.g. `slugpost_rust=debug`). `RUST_LOG`, when set,
    /// overrides this — same contract the Go port will read as `LOG_LEVEL`.
    pub log_level: String,
    /// Trust proxy headers (`CF-Connecting-IP`, `X-Forwarded-For`) for IP
    /// detection (rate limit). Set TRUST_PROXY=true when behind Cloudflare
    /// or Caddy on the same host. Default false: headers are spoofable on
    /// direct hits, so only the peer address is used.
    pub trust_proxy: bool,
    /// S3-compatible object storage (Wasabi) for media uploads.
    /// Empty = uploads disabled (503, mirrors v2 `WASABI_*` unset).
    pub wasabi_access_key: String,
    pub wasabi_secret_key: String,
    pub wasabi_bucket: String,
    pub wasabi_region: String,
    pub wasabi_endpoint: String,
    /// Per-user media quota (assets + thumbnails, post-process sizes).
    /// 0 = unlimited for that dimension. Admins bypass both dimensions.
    pub asset_max_count_per_user: i64,
    pub asset_max_bytes_per_user: i64,
    /// Per-user upload rate (starts per minute). 0 = unlimited.
    pub asset_upload_rate_per_minute: u32,
    /// Service-to-service token for /api/v1/moderation/* (never user-based).
    /// Empty = moderation API disabled (503, mirrors v2).
    pub moderation_api_token: String,
    /// AI reviewer (OpenRouter Decisions API): server-side key for the
    /// in-process moderation worker. Empty = worker skips (no reviews).
    pub openrouter_api_key: String,
    /// Reviewer decision model. Overridable without a rebuild; the default
    /// is the locked-in reviewer.
    pub openrouter_model: String,
    /// Decisions API base (no trailing path). Overridable for tests
    /// (fake HTTP stub) and endpoint migrations.
    pub openrouter_base_url: String,
    /// Second brain (OpenCode Go gateway): server-side key consulted only
    /// when the first reviewer is unsure (hold / low-confidence delete).
    /// Empty = holds go straight to a human.
    pub opencode_api_key: String,
    /// Second-brain model (bare ID, no provider prefix).
    pub opencode_model: String,
    /// Third-brain model (bare ID). Same gateway + key as the second brain.
    pub opencode_third_model: String,
    /// Second-brain endpoint base (no trailing path).
    pub opencode_base_url: String,
    /// Master switch for the reviewer worker (MODERATE_ENABLE=0 pauses it).
    pub moderate_enable: bool,
    /// CNAME target shown in the domain setup UI (e.g. cname.slugpost.com).
    pub cname_target: String,
}

fn get(k: &str, def: &str) -> String {
    env::var(k).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| def.to_string())
}

fn get_bool(k: &str, def: bool) -> bool {
    match env::var(k) {
        Ok(v) if !v.is_empty() => matches!(v.to_lowercase().trim(), "1" | "true" | "yes" | "on"),
        _ => def,
    }
}

fn get_int(k: &str, def: i64) -> i64 {
    match env::var(k) {
        Ok(v) => v.trim().parse().unwrap_or(def),
        _ => def,
    }
}

/// Load `.env` (repo root) into this process: real env wins, `.env` fills
/// gaps. Missing file is not an error (prod uses real env / systemd
/// EnvironmentFile). Minimal parser, mirrors `tools/dev` `load_dotenv`:
/// `KEY=VALUE`, skips blanks/`#`, strips `export ` and quotes.
pub fn load_dotenv(path: &str) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty()
            || key.contains([' ', '\t', '"', '\''])
            || env::var(key).is_ok()
        {
            continue;
        }
        let mut val = v.trim();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = &val[1..val.len() - 1];
        }
        env::set_var(key, val);
    }
}

impl Config {
    pub fn load() -> Self {
        Self {
            port: get("PORT", "8081"),
            db_path: get("DB_PATH", "./data/app.db"),
            base_url: get("BASE_URL", "http://localhost:8081"),
            env: get("APP_ENV", "dev"),
            email_driver: get("EMAIL_DRIVER", "log"),
            from_email: get("FROM_EMAIL", "noreply@example.com"),
            resend_key: get("RESEND_API_KEY", ""),
            cf_token: get("CF_API_TOKEN", ""),
            cf_account_id: get("CF_ACCOUNT_ID", ""),
            google_client_id: get("GOOGLE_CLIENT_ID", ""),
            google_client_secret: get("GOOGLE_CLIENT_SECRET", ""),
            require_email_verification: get_bool("REQUIRE_EMAIL_VERIFICATION", true),
            access_log: match env::var("ACCESS_LOG") {
                Ok(v) if !v.is_empty() => AccessLogMode::parse(&v),
                _ => AccessLogMode::On,
            },
            slow_query_ms: get_int("SLOW_QUERY_MS", 0),
            db_pool_size: get_int("DB_POOL_SIZE", 0),
            enable_json_api: get_bool("ENABLE_JSON_API", false),
            log_level: get("LOG_LEVEL", "info"),
            trust_proxy: get_bool("TRUST_PROXY", false),
            wasabi_access_key: get("WASABI_ACCESS_KEY", ""),
            wasabi_secret_key: get("WASABI_SECRET_KEY", ""),
            wasabi_bucket: get("WASABI_BUCKET", ""),
            wasabi_region: get("WASABI_REGION", "ap-southeast-1"),
            wasabi_endpoint: get("WASABI_ENDPOINT", ""),
            asset_max_count_per_user: get_int("ASSET_MAX_COUNT_PER_USER", 250),
            asset_max_bytes_per_user: get_int("ASSET_MAX_BYTES_PER_USER", 150 * 1024 * 1024),
            asset_upload_rate_per_minute: get_int("ASSET_UPLOAD_RATE_PER_MINUTE", 10).max(0) as u32,
            moderation_api_token: get("MODERATION_API_TOKEN", ""),
            openrouter_api_key: env::var("OPENROUTER_API")
                .ok()
                .filter(|v| !v.is_empty())
                .or_else(|| env::var("OPENROUTER_API_KEY").ok().filter(|v| !v.is_empty()))
                .unwrap_or_default(),
            openrouter_model: get("OPENROUTER_MODEL", "respan/span-02"),
            openrouter_base_url: get("OPENROUTER_BASE_URL", "https://openrouter.ai/api"),
            opencode_api_key: get("OPENCODE_API", ""),
            opencode_model: get("OPENCODE_MODEL", "muse-ember-1.1"),
            opencode_third_model: get("OPENCODE_THIRD_MODEL", "deepseek-v4.1-flash"),
            opencode_base_url: get("OPENCODE_BASE_URL", "https://opencode.ai/inference/go/openai/v1"),
            moderate_enable: get_bool("MODERATE_ENABLE", false),
            cname_target: get("CNAME_TARGET", "cname.slugpost.com"),
        }
    }

    /// S3-compatible storage configured (all WASABI_* present).
    /// Uploads 503 otherwise (mirrors v2).
    #[allow(dead_code)]
    pub fn s3_enabled(&self) -> bool {
        !self.wasabi_access_key.is_empty()
            && !self.wasabi_secret_key.is_empty()
            && !self.wasabi_bucket.is_empty()
            && !self.wasabi_endpoint.is_empty()
    }

    /// Moderation API configured (service token present).
    #[allow(dead_code)]
    pub fn moderation_enabled(&self) -> bool {
        !self.moderation_api_token.is_empty()
    }

    /// AI reviewer active: master switch on AND a server-side key present.
    /// Missing key is not a boot problem (reviews just don't run) — the
    /// worker logs one line and skips, so keyless dev stays quiet.
    pub fn reviewer_enabled(&self) -> bool {
        self.moderate_enable && !self.openrouter_api_key.is_empty()
    }

    /// Second brain active: master switch on AND a second-brain key present.
    /// Missing key is not a boot problem — holds just go to a human.
    #[allow(dead_code)]
    pub fn second_brain_enabled(&self) -> bool {
        self.moderate_enable && !self.opencode_api_key.is_empty()
    }

    pub fn is_dev(&self) -> bool {
        self.env != "prod"
    }

    /// Google OAuth is configured (login button shows, routes live).
    /// Disabled when both are empty; half-configured (exactly one set)
    /// is a boot problem, see problems().
    pub fn google_enabled(&self) -> bool {
        !self.google_client_id.is_empty() && !self.google_client_secret.is_empty()
    }
}

/// Boot-blocking misconfiguration: one bad var plus its fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub var: &'static str,
    pub got: String,
    pub want: &'static str,
    pub fix: &'static str,
}

impl Config {

    /// Every boot-blocking misconfiguration at once (fail-all, not
    /// fail-one-fix-one). Mirrors slugpost Go `Config.Problems()`.
    pub fn problems(&self) -> Vec<Problem> {
        let mut out: Vec<Problem> = Vec::new();
        match self.email_driver.as_str() {
            "log" | "resend" | "cloudflare" => {}
            _ => out.push(Problem {
                var: "EMAIL_DRIVER",
                got: self.email_driver.clone(),
                want: "log|resend|cloudflare",
                fix: "EMAIL_DRIVER=log (Gmail-only: no outbound mail) or resend|cloudflare — see .env.example",
            }),
        }
        if self.email_driver == "resend" && self.resend_key.is_empty() {
            out.push(Problem {
                var: "RESEND_API_KEY",
                got: "(empty)".into(),
                want: "re_...",
                fix: "RESEND_API_KEY=re_... from resend.com — see .env.example",
            });
        }
        if self.email_driver == "cloudflare" && self.cf_token.is_empty() {
            out.push(Problem {
                var: "CF_API_TOKEN",
                got: "(empty)".into(),
                want: "non-empty token",
                fix: "CF_API_TOKEN=... + CF_ACCOUNT_ID=... — see .env.example",
            });
        }
        if self.email_driver == "cloudflare" && self.cf_account_id.is_empty() {
            out.push(Problem {
                var: "CF_ACCOUNT_ID",
                got: "(empty)".into(),
                want: "non-empty account id",
                fix: "CF_ACCOUNT_ID=... — see .env.example",
            });
        }
        // No prod refusal for EMAIL_DRIVER=log: this deployment is
        // Gmail-only (Google OAuth, no passwords, no resets) — no outbound
        // mail exists by design, so log is the correct prod driver until
        // resend/cloudflare credentials are added.
        if self.env == "prod" && (self.base_url.is_empty() || self.base_url == "http://localhost:8081") {
            out.push(Problem {
                var: "BASE_URL",
                got: if self.base_url.is_empty() { "(empty)".into() } else { self.base_url.clone() },
                want: "https://your-domain",
                fix: "BASE_URL=https://example.com (used in email links) — see .env.example",
            });
        }
        if (self.google_client_id.is_empty()) != (self.google_client_secret.is_empty()) {
            out.push(Problem {
                var: "GOOGLE_CLIENT_ID",
                got: "half-configured".into(),
                want: "both or none",
                fix: "GOOGLE_CLIENT_ID + GOOGLE_CLIENT_SECRET must be set together (Google OAuth stays disabled otherwise) — see .env.example",
            });
        }
        if self.port.trim().is_empty() {
            out.push(Problem {
                var: "PORT",
                got: "(empty)".into(),
                want: "8081",
                fix: "PORT=8081 — see .env.example",
            });
        }
        if self.db_path.trim().is_empty() {
            out.push(Problem {
                var: "DB_PATH",
                got: "(empty)".into(),
                want: "./data/app.db",
                fix: "DB_PATH=./data/app.db — see .env.example",
            });
        }
        if !self.from_email.is_empty() && !self.from_email.contains('@') {
            out.push(Problem {
                var: "FROM_EMAIL",
                got: self.from_email.clone(),
                want: "you@example.com",
                fix: "FROM_EMAIL=noreply@example.com — see .env.example",
            });
        }
        out
    }

    /// Copy-pasteable table for boot logs.
    pub fn format_problems(ps: &[Problem]) -> String {
        let mut b = String::from("refusing to boot: fix env then restart (see .env.example):\n");
        b.push_str("  VAR              GOT                  WANT                         FIX\n");
        for p in ps {
            let got = if p.got.len() > 20 { &p.got[..20] } else { &p.got };
            b.push_str(&format!("  {:16} {:20} {:28} {}\n", p.var, got, p.want, p.fix));
        }
        b.trim_end().to_string()
    }

    /// Mirror slugpost Go Validate(): refuse to boot in footgun configs.
    pub fn validate(&self) -> Result<(), String> {
        let ps = self.problems();
        if ps.is_empty() {
            Ok(())
        } else {
            Err(Self::format_problems(&ps))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Cargo runs tests in parallel threads and process env is global:
    // every env-mutating test below must hold this lock and restore vars.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn saved(key: &str) -> Option<String> {
        env::var(key).ok()
    }

    fn restore(key: &str, val: Option<String>) {
        match val {
            Some(v) => env::set_var(key, v),
            None => env::remove_var(key),
        }
    }

    fn test_cfg(env_name: &str, driver: &str, base_url: &str) -> Config {
        Config {
            port: "8081".into(),
            db_path: "./data/app.db".into(),
            base_url: base_url.into(),
            env: env_name.into(),
            email_driver: driver.into(),
            from_email: "noreply@example.com".into(),
            resend_key: "re_test".into(),
            cf_token: "tok".into(),
            cf_account_id: "acc".into(),
            google_client_id: "".into(),
            google_client_secret: "".into(),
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
            openrouter_base_url: "https://openrouter.ai/api".into(),
            opencode_api_key: "".into(),
            opencode_model: "muse-ember-1.1".into(),
            opencode_third_model: "deepseek-v4.1-flash".into(),
            opencode_base_url: "https://opencode.ai/inference/go/openai/v1".into(),
            moderate_enable: true,
            cname_target: "cname.slugpost.com".into(),
            require_email_verification: true,
            access_log: AccessLogMode::On,
            slow_query_ms: 0,
            db_pool_size: 0,
            enable_json_api: false,
            log_level: "info".into(),
            trust_proxy: false,
        }
    }

    #[test]
    fn second_brain_enabled_needs_switch_and_key() {
        let mut c = test_cfg("dev", "log", "http://localhost:8081");
        assert!(!c.second_brain_enabled(), "empty key means holds go to a human");
        c.opencode_api_key = "oc_test".into();
        assert!(c.second_brain_enabled());
        c.moderate_enable = false;
        assert!(!c.second_brain_enabled(), "switch off pauses the worker");
    }
    #[test]
    fn reviewer_enabled_needs_switch_and_key() {
        let mut c = test_cfg("dev", "log", "http://localhost:8081");
        assert!(!c.reviewer_enabled(), "empty key reviews nothing");
        c.openrouter_api_key = "or_test".into();
        assert!(c.reviewer_enabled());
        c.moderate_enable = false;
        assert!(!c.reviewer_enabled(), "switch off pauses the worker");
    }

    #[test]
    fn get_bool_truthy_values() {
        let _guard = lock();
        let key = "FONDASI_TEST_GET_BOOL";
        let prev = saved(key);
        for v in ["1", "true", "TRUE", "True", "yes", "YES", "on", "On", "  yes  "] {
            env::set_var(key, v);
            assert!(get_bool(key, false), "expected truthy for {v:?}");
        }
        restore(key, prev);
    }

    #[test]
    fn get_bool_falsy_and_default_values() {
        let _guard = lock();
        let key = "FONDASI_TEST_GET_BOOL";
        let prev = saved(key);
        // Non-empty but not truthy -> false, even when the default is true.
        for v in ["0", "false", "FALSE", "no", "off", "OFF", "maybe", "2", "trueish"] {
            env::set_var(key, v);
            assert!(!get_bool(key, true), "expected falsy for {v:?}");
            assert!(!get_bool(key, false), "expected falsy for {v:?}");
        }
        // Empty and unset fall back to the default.
        env::set_var(key, "");
        assert!(get_bool(key, true));
        assert!(!get_bool(key, false));
        env::remove_var(key);
        assert!(get_bool(key, true));
        assert!(!get_bool(key, false));
        restore(key, prev);
    }

    #[test]
    fn load_reads_env_and_defaults() {
        let _guard = lock();
        let keys = ["PORT", "DB_PATH", "BASE_URL", "APP_ENV", "EMAIL_DRIVER", "REQUIRE_EMAIL_VERIFICATION", "ACCESS_LOG", "LOG_LEVEL", "TRUST_PROXY", "SLOW_QUERY_MS", "ENABLE_JSON_API"];
        let prev: Vec<(String, Option<String>)> =
            keys.iter().map(|k| (k.to_string(), saved(k))).collect();
        env::set_var("PORT", "9999");
        env::set_var("DB_PATH", "/tmp/x.db");
        env::set_var("BASE_URL", "https://example.com");
        env::set_var("APP_ENV", "prod");
        env::set_var("EMAIL_DRIVER", "resend");
        env::set_var("REQUIRE_EMAIL_VERIFICATION", "false");
        env::set_var("ACCESS_LOG", "false");
        env::set_var("LOG_LEVEL", "warn");
        env::set_var("TRUST_PROXY", "true");
        env::set_var("SLOW_QUERY_MS", "50");
        env::set_var("ENABLE_JSON_API", "true");
        let cfg = Config::load();
        assert_eq!(cfg.port, "9999");
        assert_eq!(cfg.db_path, "/tmp/x.db");
        assert_eq!(cfg.base_url, "https://example.com");
        assert_eq!(cfg.env, "prod");
        assert_eq!(cfg.email_driver, "resend");
        assert!(!cfg.require_email_verification);
        assert_eq!(cfg.access_log, AccessLogMode::Off);
        assert_eq!(cfg.log_level, "warn");
        assert!(cfg.trust_proxy);
        assert_eq!(cfg.slow_query_ms, 50);
        assert!(cfg.enable_json_api);
        // Empty values fall back to defaults.
        env::set_var("PORT", "");
        env::remove_var("REQUIRE_EMAIL_VERIFICATION");
        env::remove_var("ACCESS_LOG");
        env::remove_var("LOG_LEVEL");
        env::remove_var("SLOW_QUERY_MS");
        env::remove_var("ENABLE_JSON_API");
        let cfg = Config::load();
        assert_eq!(cfg.port, "8081");
        assert!(cfg.require_email_verification);
        assert_eq!(cfg.access_log, AccessLogMode::On);
        assert_eq!(cfg.log_level, "info");
        assert_eq!(cfg.slow_query_ms, 0);
        assert!(!cfg.enable_json_api);
        for (k, v) in prev {
            restore(&k, v);
        }
    }

    #[test]
    fn access_log_mode_parse() {
        assert_eq!(AccessLogMode::parse("true"), AccessLogMode::On);
        assert_eq!(AccessLogMode::parse("1"), AccessLogMode::On);
        assert_eq!(AccessLogMode::parse("YES"), AccessLogMode::On);
        assert_eq!(AccessLogMode::parse("false"), AccessLogMode::Off);
        assert_eq!(AccessLogMode::parse("0"), AccessLogMode::Off);
        assert_eq!(AccessLogMode::parse("off"), AccessLogMode::Off);
        assert_eq!(AccessLogMode::parse("errors"), AccessLogMode::Errors);
        assert_eq!(AccessLogMode::parse("ERROR"), AccessLogMode::Errors);
        // old boolean files keep working: unknown non-empty degrades to Off
        assert_eq!(AccessLogMode::parse("bogus"), AccessLogMode::Off);
    }

    #[test]
    fn access_log_errors_value_loads() {
        let _guard = lock();
        let prev = saved("ACCESS_LOG");
        env::set_var("ACCESS_LOG", "errors");
        assert_eq!(Config::load().access_log, AccessLogMode::Errors);
        restore("ACCESS_LOG", prev);
    }

    #[test]
    fn google_enabled_and_half_configured() {
        let mut c = test_cfg("dev", "log", "http://localhost:8081");
        assert!(!c.google_enabled());
        assert!(c.problems().is_empty());
        c.google_client_id = "id".into();
        c.google_client_secret = "sec".into();
        assert!(c.google_enabled());
        assert!(c.problems().is_empty());
        // Half-configured OAuth can never complete: boot problem.
        c.google_client_secret = "".into();
        assert!(!c.google_enabled());
        assert!(c.problems().iter().any(|p| p.var == "GOOGLE_CLIENT_ID"));
    }

    #[test]
    fn google_env_loads() {
        let _guard = lock();
        let (k1, k2) = ("GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_SECRET");
        let p1 = saved(k1);
        let p2 = saved(k2);
        env::set_var(k1, "cid");
        env::set_var(k2, "csec");
        assert!(Config::load().google_enabled());
        env::remove_var(k1);
        env::remove_var(k2);
        assert!(!Config::load().google_enabled());
        restore(k1, p1);
        restore(k2, p2);
    }

    #[test]
    fn is_dev_true_for_non_prod() {
        assert!(test_cfg("dev", "log", "http://localhost:8081").is_dev());
        assert!(test_cfg("test", "log", "").is_dev());
        assert!(!test_cfg("prod", "resend", "https://example.com").is_dev());
    }

    #[test]
    fn validate_accepts_prod_log_driver_gmail_only() {
        // Gmail-only deployment sends no mail: log is a valid prod driver.
        assert!(test_cfg("prod", "log", "https://example.com").validate().is_ok());
    }

    #[test]
    fn validate_rejects_prod_localhost_base_url() {
        let err = test_cfg("prod", "log", "http://localhost:8081").validate().unwrap_err();
        assert!(err.contains("BASE_URL"), "{err}");
    }

    #[test]
    fn validate_rejects_prod_empty_base_url() {
        let err = test_cfg("prod", "log", "").validate().unwrap_err();
        assert!(err.contains("BASE_URL"), "{err}");
    }

    #[test]
    fn validate_accepts_prod_https_and_dev() {
        assert!(test_cfg("prod", "log", "https://example.com").validate().is_ok());
        assert!(test_cfg("prod", "resend", "https://example.com").validate().is_ok());
        assert!(test_cfg("dev", "log", "http://localhost:8081").validate().is_ok());
        assert!(test_cfg("dev", "log", "").validate().is_ok());
    }

    #[test]
    fn problems_catches_every_bad_var() {
        let mut c = test_cfg("prod", "bogus", "");
        c.port = "".into();
        c.db_path = "".into();
        c.from_email = "not-an-email".into();
        let ps = c.problems();
        let vars: Vec<&str> = ps.iter().map(|p| p.var).collect();
        for want in ["EMAIL_DRIVER", "BASE_URL", "PORT", "DB_PATH", "FROM_EMAIL"] {
            assert!(vars.contains(&want), "missing {want} in {vars:?}");
        }
        // driver-specific keys
        let mut c = test_cfg("dev", "resend", "http://localhost:8081");
        c.resend_key = "".into();
        assert!(c.problems().iter().any(|p| p.var == "RESEND_API_KEY"));
        c.email_driver = "cloudflare".into();
        c.cf_token = "".into();
        c.cf_account_id = "".into();
        assert!(c.problems().iter().any(|p| p.var == "CF_API_TOKEN"));
        assert!(c.problems().iter().any(|p| p.var == "CF_ACCOUNT_ID"));
        // clean config: no problems
        assert!(test_cfg("dev", "log", "http://localhost:8081").problems().is_empty());
        // table format renders every problem on its own line
        let table = Config::format_problems(&ps);
        assert!(table.contains("refusing to boot") && table.contains("FROM_EMAIL"), "{table}");
        assert_eq!(table.lines().count(), ps.len() + 2);
    }

    #[test]
    fn slow_query_ms_parses() {
        let _guard = lock();
        let prev = saved("SLOW_QUERY_MS");
        env::set_var("SLOW_QUERY_MS", "100");
        assert_eq!(Config::load().slow_query_ms, 100);
        env::set_var("SLOW_QUERY_MS", "bogus");
        assert_eq!(Config::load().slow_query_ms, 0);
        env::remove_var("SLOW_QUERY_MS");
        assert_eq!(Config::load().slow_query_ms, 0);
        restore("SLOW_QUERY_MS", prev);
    }

    #[test]
    fn dotenv_parsing_and_real_env_wins() {
        let _guard = lock();
        let dir = std::env::temp_dir().join(format!("slugpost-dotenv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(".env");
        std::fs::write(
            &p,
            "# comment\n\nFONDASI_TEST_DOTENV_A=9090\nFONDASI_TEST_DOTENV_B=\"hello world\"\nexport FONDASI_TEST_DOTENV_C='a b'\nBAD LINE WITHOUT EQUALS\n",
        )
        .unwrap();
        for k in ["FONDASI_TEST_DOTENV_A", "FONDASI_TEST_DOTENV_B", "FONDASI_TEST_DOTENV_C"] {
            env::remove_var(k);
        }
        load_dotenv(p.to_str().unwrap());
        assert_eq!(env::var("FONDASI_TEST_DOTENV_A").unwrap(), "9090");
        assert_eq!(env::var("FONDASI_TEST_DOTENV_B").unwrap(), "hello world");
        assert_eq!(env::var("FONDASI_TEST_DOTENV_C").unwrap(), "a b");
        // Real env wins over the file.
        env::set_var("FONDASI_TEST_DOTENV_A", "8080");
        load_dotenv(p.to_str().unwrap());
        assert_eq!(env::var("FONDASI_TEST_DOTENV_A").unwrap(), "8080");
        for k in ["FONDASI_TEST_DOTENV_A", "FONDASI_TEST_DOTENV_B", "FONDASI_TEST_DOTENV_C"] {
            env::remove_var(k);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn restore_unset_key_removes_var() {
        let _guard = lock();
        env::set_var("FONDASI_TEST_RESTORE_ME", "x");
        restore("FONDASI_TEST_RESTORE_ME", None);
        assert!(env::var("FONDASI_TEST_RESTORE_ME").is_err());
        restore("FONDASI_TEST_RESTORE_ME", Some("y".into()));
        assert_eq!(env::var("FONDASI_TEST_RESTORE_ME").unwrap(), "y");
        env::remove_var("FONDASI_TEST_RESTORE_ME");
    }

    #[test]
    fn dotenv_missing_file_is_noop() {
        let _guard = lock();
        load_dotenv(
            std::env::temp_dir()
                .join("slugpost-dotenv-nonexistent")
                .to_str()
                .unwrap(),
        );
    }
}
