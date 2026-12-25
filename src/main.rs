#![recursion_limit = "256"]

mod assets;
mod audit;
mod auth;
mod config;
mod cookies;
mod db;
mod handler;
mod invariants;
mod jobs;
mod mail;
mod markdown;
mod middleware;
mod moderate;
mod s3;
mod templates;
mod validate;

use std::sync::Arc;

use mimalloc::MiMalloc;
use ntex::web::{self};
use ntex::SharedCfg;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[ntex::main(panic_handling = true)]
async fn main() -> std::io::Result<()> {
    // `.env` first (real env wins): direct runs (`cargo run`) honor the
    // same file the dev manager loads. Missing file is fine (prod).
    config::load_dotenv(".env");
    let cfg = config::Config::load();
    if let Err(e) = cfg.validate() {
        eprintln!("{e}");
        std::process::exit(1);
    }

    // Verbosity: RUST_LOG (standard tracing override) wins when set,
    // otherwise LOG_LEVEL from env (default "info"). Same contract the Go
    // port will read as LOG_LEVEL — one name, both repos.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::try_new(cfg.log_level.clone())
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    });
    if cfg.is_dev() {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    } else {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .init();
    }

    // ntex workers == read connections (one per worker thread).
    let workers = if cfg.db_pool_size > 0 {
        cfg.db_pool_size as usize
    } else {
        db::default_pool_size()
    };
    tracing::info!("sqlite: {workers} read connections (1 per worker) + 1 writer thread");
    let pool = if cfg.db_pool_size > 0 {
        db::open_sized(&cfg.db_path, workers)
    } else {
        db::open(&cfg.db_path)
    };
    db::migrate(&pool);
    db::set_slow_threshold(cfg.slow_query_ms);
    assets::load("./web/static");
    // Purge expired/used tokens + scheduled/expired posts on every boot
    // (no scheduled purge job by decision Dec 2026 — restarts on each
    // deploy keep it fresh; dead rows between deploys are harmless).
    {
        let p = pool.clone();
        match db::write(&p, |c| db::purge::purge(c)).await {
            Ok((s, r, v)) if s + r + v > 0 => {
                tracing::info!("purge: removed sessions={s} resets={r} verifications={v}")
            }
            Err(e) => tracing::warn!("purge failed: {e}"),
            _ => {}
        }
        let p2 = pool.clone();
        match db::write(&p2, |c| db::domains::purge_expired(c)).await {
            Ok(n) if n > 0 => tracing::info!("purge: removed pending_domains={n}"),
            Err(e) => tracing::warn!("pending domain purge failed: {e}"),
            _ => {}
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        match db::write(&p, move |c| db::posts::sweep(c, now)).await {
            Ok((promoted, deleted)) if promoted + deleted > 0 => {
                tracing::info!("sweep: promoted={promoted} expired={deleted}")
            }
            Err(e) => tracing::warn!("sweep failed: {e}"),
            _ => {}
        }
    }

    let (auth_rl, view_rl, device_rl) = handler::Shared::rate_limiters(cfg.trust_proxy);
    let shared = Arc::new(handler::Shared {
        pool: pool.clone(),
        cfg: Arc::new(cfg.clone()),
        mail: mail::new_sender(&cfg).into(),
        static_dir: "./web/static".to_string(),
        public_dir: "./web/public".to_string(),
        blog_dir: "./blog".to_string(),
        publish_limit: middleware::publish_limit::PublishLimit::new(),
        upload_limit: middleware::upload_limit::UploadLimit::new(),
        auth_rl,
        view_rl,
        device_rl,
        decode_semaphore: Arc::new(tokio::sync::Semaphore::new(1)),
        started_at: std::time::Instant::now(),
    });
    // Async mail queue (drains jobs.mail in the background, adaptive poll).
    ntex::rt::spawn(jobs::start(pool.clone(), shared.mail.clone()));
    // AI moderation reviewer (30s ticks, no-op without OPENROUTER_API).
    ntex::rt::spawn(moderate::start(pool.clone(), shared.cfg.clone()));
    // Hourly hygiene (v2 parity + token cleanup): promote due schedules,
    // delete expired posts/domains, purge expired sessions/tokens, then
    // best-effort WAL checkpoint (PASSIVE). No scheduled cron by decision
    // Dec 2026 — in-app is the only cleanup; silent when idle.
    ntex::rt::spawn(async move {
        loop {
            ntex::time::sleep(ntex::time::Millis(3_600_000)).await;
            let p = pool.clone();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            match db::write(&p, move |c| db::posts::sweep(c, now)).await {
                Ok((promoted, deleted)) if promoted + deleted > 0 => {
                    tracing::info!("sweep: promoted={promoted} expired={deleted}")
                }
                Err(e) => tracing::warn!("sweep failed: {e}"),
                _ => {}
            }
            let p2 = pool.clone();
            match db::write(&p2, |c| db::purge::purge(c)).await {
                Ok((s, r, v)) if s + r + v > 0 => {
                    tracing::info!("purge: removed sessions={s} resets={r} verifications={v}")
                }
                Err(e) => tracing::warn!("purge failed: {e}"),
                _ => {}
            }
            let p3 = pool.clone();
            match db::write(&p3, |c| db::domains::purge_expired(c)).await {
                Ok(n) if n > 0 => tracing::info!("purge: removed pending_domains={n}"),
                Err(e) => tracing::warn!("pending domain purge failed: {e}"),
                _ => {}
            }
            match db::checkpoint(&p).await {
                Ok((0, _, n)) if n > 0 => tracing::info!("wal checkpoint: {n} frames"),
                // PASSIVE skips whatever is pinned (traffic, litestream's tail
                // snapshot) and reports it here — no waiting, no stall.
                // Next tick retries.
                Ok((busy, _, _)) if busy != 0 => tracing::debug!("wal checkpoint busy"),
                Err(e) => tracing::warn!("checkpoint failed: {e}"),
                _ => {}
            }
        }
    });

    let addr = format!("0.0.0.0:{}", cfg.port);
    tracing::info!(
        "slugpost listening {addr} env={} db={}",
        cfg.env,
        cfg.db_path
    );
    // Idle keep-alive reaping (the Dec 2026 fd pile-up that forced the old
    // custom serve loop): 120s idle timeout between requests; long AI
    // streams are in-flight requests, covered by the 420s write timeout.
    let http_cfg = ntex::http::HttpServiceConfig::new()
        .set_keepalive_timeout(ntex::time::Seconds(120))
        .set_write_timeout(ntex::time::Seconds(420));
    let shared2 = shared.clone();
    let server = web::server_with_config(
        async move || Ok(handler::WorkerState::new(shared.clone())),
        async move |_: &handler::WorkerState| handler::app((*shared2).clone()),
    )
    .workers(workers)
    .bind(&addr, SharedCfg::new("slugpost").add(http_cfg));
    let server = match server {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            eprintln!("port {} is already in use — another server owns it (check `just dev-status`, stop the other one first, never run two)", cfg.port);
            std::process::exit(1);
        }
        Err(e) => panic!("bind {addr}: {e}"),
    };
    // ntex servers handle SIGINT/SIGTERM themselves and drain gracefully.
    server.run().await?;
    tracing::info!("bye");
    Ok(())
}
