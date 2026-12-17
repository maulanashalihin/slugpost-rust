use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::params;
use rusqlite_migration::{M, Migrations};
use std::sync::{Arc, LazyLock};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};

pub mod ai;
pub mod assets;
pub mod device;
pub mod jobs;
pub mod models;
pub mod domains;
pub mod posts;
pub mod purge;
pub mod resets;
pub mod sessions;
pub mod tokens;
pub mod users;
pub mod verifications;

pub type Pool = Arc<DbInner>;

/// Reader pool + single-writer channel. Handlers take `&Pool` and choose:
/// `blocking()` for reads (concurrent, via WAL) or `write()` for writes
/// (serialized through ONE writer thread — no write-lock contention).
/// Signatures stay `&Pool` so call sites never touch the split.
pub struct DbInner {
    readers: r2d2::Pool<SqliteConnectionManager>,
    writer: mpsc::Sender<WriteJob>,
}

/// One write job: a boxed closure that owns its reply channel, so any
/// `FnOnce(&mut Connection) -> Result<T, E>` fits in a single queue.
type WriteJob = Box<dyn FnOnce(&mut rusqlite::Connection) + Send + 'static>;

/// Bounded queue: full = backpressure on handlers, never unbounded memory.
/// 1024 is far above this app's write rate (posts, sessions, mail queue).
const WRITE_QUEUE: usize = 1024;

/// PRAGMAs for EVERY connection (pool readers + writer): WAL for concurrent
/// readers, NORMAL for fsync-per-checkpoint, 5s busy wait instead of
/// SQLITE_BUSY, 64MB cache + temp-in-RAM + 256MB mmap to cut needless I/O.
const PRAGMAS: &str = "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; \
    PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; \
    PRAGMA cache_size=-64000; PRAGMA temp_store=MEMORY; PRAGMA mmap_size=268435456;";

/// Read-pool size when nothing is configured: one connection per logical CPU.
/// On a 2-vCPU prod box this is 2, not 10 — each extra idle connection only
/// adds lock contention and fd pressure (SQLite is 1 writer + many readers).
/// std-only (`available_parallelism`), no new dependency; falls back to 4
/// when the OS won't say (some containers). Clamped 2..=32: below 2 a write
/// can starve reads, above 32 SQLite just queues on one lock anyway.
pub fn default_pool_size() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 32)
}

/// Open the DB with the automatic size (`default_pool_size()`).
pub fn open(path: &str) -> Pool {
    open_sized(path, default_pool_size())
}

/// Open the DB with an explicit read-pool size (`DB_POOL_SIZE`).
/// Clamped 1..=64 — absurd values fail loudly at the `.expect()` below
/// instead of silently starving.
pub fn open_sized(path: &str, max_size: usize) -> Pool {
    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).expect("create db dir");
        }
    }
    let manager = SqliteConnectionManager::file(path).with_init(|c| c.execute_batch(PRAGMAS));
    let readers = r2d2::Pool::builder()
        .max_size(max_size.clamp(1, 64) as u32)
        .min_idle(Some(1))
        .build(manager)
        .expect("build sqlite pool");
    // Dedicated writer connection: all writes serialize here, so pooled
    // readers never fight each other (or the writer) over the write lock.
    // Single-threaded owner: the statement cache is pure win here (no
    // contention), so give it room for the whole write working set.
    let mut wconn = rusqlite::Connection::open(path).expect("writer conn");
    wconn.execute_batch(PRAGMAS).expect("writer pragmas");
    wconn.set_prepared_statement_cache_capacity(128);
    let (tx, mut rx) = mpsc::channel::<WriteJob>(WRITE_QUEUE);
    std::thread::Builder::new()
        .name("sqlite-writer".into())
        .spawn(move || {
            while let Some(job) = rx.blocking_recv() {
                job(&mut wconn);
            }
        })
        .expect("spawn sqlite writer");
    Arc::new(DbInner { readers, writer: tx })
}

/// Test-only: Pool whose reads fail (dead path, tiny checkout timeout)
/// and whose writes fail fast (channel with no writer task behind it).
/// For /healthz 503 tests.
#[cfg(test)]
pub fn broken_for_test(dead_path: &str) -> Pool {
    let manager = SqliteConnectionManager::file(dead_path).with_init(|c| c.execute_batch(PRAGMAS));
    let readers = r2d2::Pool::builder()
        .max_size(1)
        .min_idle(Some(0))
        .connection_timeout(std::time::Duration::from_millis(100))
        .build(manager)
        .unwrap();
    let (tx, rx) = mpsc::channel::<WriteJob>(1);
    drop(rx);
    Arc::new(DbInner { readers, writer: tx })
}

/// Ordered schema migrations, one table per file (mirrors slugpost Go:
/// `migrations/0000N_name.sql`). Each new migration appends one
/// `M::up(include_str!(...))` entry here — never edit a shipped file.
/// History was squashed for the slugpost rewrite: boilerplate todos/notes
/// tables were dropped and files renumbered, so ANY database created before
/// this squash (user_version <= 10 under the old numbering) is incompatible
/// — wipe with `just dev-reset`.
/// `REGISTERED` must list every file in `migrations/` (drift-catch test below).
/// Not referenced by the migrator itself (it uses `include_str!` literals);
/// the test compares this list against the directory.
#[allow(dead_code)]
pub const REGISTERED: &[&str] = &[
    "00001_users.sql",
    "00002_sessions.sql",
    "00003_resets.sql",
    "00004_verifications.sql",
    "00005_jobs.sql",
    "00006_role.sql",
    "00007_google_id.sql",
    "00008_users_slugpost.sql",
    "00009_posts.sql",
    "00010_domains.sql",
    "00011_pending_domains.sql",
    "00012_assets.sql",
    "00013_ai_providers.sql",
    "00014_posts_edit_token.sql",
    "00015_pending_token.sql",
    "00016_users_theme.sql",
    "00017_posts_body_font.sql",
    "00018_hot_path_indexes.sql",
    "00019_posts_builder_doc.sql",
    "00020_posts_moderation.sql",
    "00021_ai_image_sources.sql",
    "00022_api_tokens.sql",
    "00023_device_codes.sql",
];

static MIGRATIONS: LazyLock<Migrations<'static>> = LazyLock::new(|| {
    // One-way only: this app never downgrades. A bad deploy restores from
    // backup (litestream / `just backup`) — schema rollbacks are not a
    // recovery strategy, half-applied downs corrupt more than they fix.
    Migrations::new(vec![
        M::up(include_str!("../migrations/00001_users.sql")),
        M::up(include_str!("../migrations/00002_sessions.sql")),
        M::up(include_str!("../migrations/00003_resets.sql")),
        M::up(include_str!("../migrations/00004_verifications.sql")),
        M::up(include_str!("../migrations/00005_jobs.sql")),
        M::up(include_str!("../migrations/00006_role.sql")),
        M::up(include_str!("../migrations/00007_google_id.sql")),
        M::up(include_str!("../migrations/00008_users_slugpost.sql")),
        M::up(include_str!("../migrations/00009_posts.sql")),
        M::up(include_str!("../migrations/00010_domains.sql")),
        M::up(include_str!("../migrations/00011_pending_domains.sql")),
        M::up(include_str!("../migrations/00012_assets.sql")),
        M::up(include_str!("../migrations/00013_ai_providers.sql")),
        M::up(include_str!("../migrations/00014_posts_edit_token.sql")),
        M::up(include_str!("../migrations/00015_pending_token.sql")),
        M::up(include_str!("../migrations/00016_users_theme.sql")),
        M::up(include_str!("../migrations/00017_posts_body_font.sql")),
        M::up(include_str!("../migrations/00018_hot_path_indexes.sql")),
        M::up(include_str!("../migrations/00019_posts_builder_doc.sql")),
        M::up(include_str!("../migrations/00020_posts_moderation.sql")),
        M::up(include_str!("../migrations/00021_ai_image_sources.sql")),
        M::up(include_str!("../migrations/00022_api_tokens.sql")),
        M::up(include_str!("../migrations/00023_device_codes.sql")),
    ])
});

/// Run embedded migrations (rusqlite_migration tracks progress in
/// `PRAGMA user_version`, no history table).
pub fn migrate(pool: &Pool) {
    let mut conn = pool.readers.get().expect("db conn for migrate");
    MIGRATIONS.to_latest(&mut conn).expect("migrate");
}

/// Slow-query threshold in ms (mirrors Go `SLOW_QUERY_MS`, 0 = off).
/// Set once at boot from config; every `blocking()`/`write()` call slower
/// than this logs a warn split into queued vs executing time (Go wraps
/// sql.DB; here all DB access funnels through these two, so coverage is
/// equivalent).
static SLOW_MS: AtomicI64 = AtomicI64::new(0);

pub fn set_slow_threshold(ms: i64) {
    SLOW_MS.store(ms, Ordering::Relaxed);
}

/// Run a blocking DB closure on tokio's blocking pool. Never call rusqlite
/// directly on an async worker (would stall the reactor).
/// The closure gets `&mut Connection` so multi-statement writes can use
/// `c.transaction()`; read-only closures keep working unchanged.
/// Slow calls log `duration_ms` (threshold `SLOW_QUERY_MS`) split into
/// `queued_ms` (spawn scheduling + pool checkout) vs `exec_ms` (the closure
/// itself) — lock/queue contention and genuinely slow SQL look identical
/// in a single number, and this split tells them apart.
pub async fn blocking<F, T, E>(pool: &Pool, f: F) -> Result<T, String>
where
    F: FnOnce(&mut rusqlite::Connection) -> Result<T, E> + Send + 'static,
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let pool = pool.clone();
    let enqueued = Instant::now();
    let out = tokio::task::spawn_blocking(move || {
        let mut conn = match pool.readers.get() {
            Ok(c) => c,
            Err(e) => return (Err(e.to_string()), 0),
        };
        let t_exec = Instant::now();
        let r = f(&mut conn).map_err(|e| e.to_string());
        (r, t_exec.elapsed().as_millis() as i64)
    })
    .await
    .map_err(|e| e.to_string())?;
    let (r, exec_ms) = out;
    time_slow_split(enqueued, exec_ms);
    r
}

/// Run a write closure on the SINGLE writer thread. Same ergonomics as
/// `blocking()`, but every write in the process serializes through one
/// connection: no write-lock contention, `busy_timeout` never trips.
/// Reads MUST stay on `blocking()` — routing them here would throw away
/// WAL's concurrent readers for zero benefit.
pub async fn write<F, T, E>(pool: &Pool, f: F) -> Result<T, String>
where
    F: FnOnce(&mut rusqlite::Connection) -> Result<T, E> + Send + 'static,
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let start = Instant::now();
    let (reply_tx, reply_rx) = oneshot::channel();
    // The closure carries its own reply channel, so heterogeneous
    // result types share one job queue without an enum. The writer stamps
    // execution time so the slow log can split queue-wait from real work.
    let job: WriteJob = Box::new(move |conn| {
        let t_exec = Instant::now();
        let out = f(conn).map_err(|e| e.to_string());
        let _ = reply_tx.send((out, t_exec.elapsed().as_millis() as i64));
    });
    pool.writer
        .send(job)
        .await
        .map_err(|_| "db writer gone".to_string())?;
    let (out, exec_ms) = reply_rx
        .await
        .map_err(|_| "db writer dropped job".to_string())?;
    time_slow_split(start, exec_ms);
    out
}

/// Cached write: same as `Connection::execute` but reuses the parsed
/// statement from the connection cache. USE ONLY WHERE THE CONNECTION IS
/// NEVER SHARED ACROSS THREADS — i.e. the single writer thread, which runs
/// everything sequentially (parse once, hit forever). On pooled connections
/// under concurrency the shared-cache bookkeeping (an `Arc<str>` alloc per
/// call through the global allocator) loses to lock contention — measured ~5x
/// slower than plain `prepare` under 100-way concurrency. So: pool reads stay
/// plain, writer-thread writes use this. Only for FIXED SQL strings — never
/// pass dynamically built SQL here (unbounded cache growth); `resets.rs`
/// keeps plain `execute` for its table-parameterized statements.
pub fn exec_cached<P>(conn: &rusqlite::Connection, sql: &str, params: P) -> rusqlite::Result<usize>
where
    P: rusqlite::Params,
{
    conn.prepare_cached(sql)?.execute(params)
}

/// Best-effort WAL checkpoint (PASSIVE): fold whatever `-wal` frames are
/// safe into the main DB file right now, skipping anything a reader or
/// writer (or litestream's tail snapshot) currently pins. PASSIVE never
/// waits and never takes an exclusive lock, so it can never stall the
/// writer thread or trip the slow-query warn — the property that matters
/// here (backup/replication stays secondary to serving traffic).
/// Auto-checkpoint (every ~1000 pages) already bounds growth; this just
/// keeps the file small on a schedule. Returns
/// (busy, wal_frames, checkpointed_frames) like the pragma does.
pub async fn checkpoint(pool: &Pool) -> Result<(i64, i64, i64), String> {
    write(pool, |c| {
        c.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
            Ok::<_, rusqlite::Error>((r.get(0)?, r.get(1)?, r.get(2)?))
        })
    })
    .await
}

fn time_slow_split(start: Instant, exec_ms: i64) {
    let threshold = SLOW_MS.load(Ordering::Relaxed);
    if threshold > 0 {
        let total_ms = start.elapsed().as_millis() as i64;
        if total_ms >= threshold {
            tracing::warn!(
                duration_ms = total_ms,
                threshold_ms = threshold,
                queued_ms = (total_ms - exec_ms).max(0),
                exec_ms = exec_ms,
                "slow query"
            );
        }
    }
}

/// Ping for /healthz.
pub async fn ping(pool: &Pool) -> Result<(), String> {
    blocking(pool, |c| c.query_row("SELECT 1", params![], |r| r.get::<_, i64>(0))).await?;
    Ok(())
}

#[cfg(test)]
pub mod testutil {
    use super::Pool;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    /// Temp DB file per test. The pool MUST stay alive while the test uses it.
    /// Never :memory: — each pool connection would be a different DB.
    pub fn test_pool() -> (Pool, r2d2::PooledConnection<r2d2_sqlite::SqliteConnectionManager>) {
        let p = std::env::temp_dir().join(format!(
            "fr-test-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let p = p.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&p);
        let pool = super::open(&p);
        super::migrate(&pool);
        let conn = pool.readers.get().unwrap();
        (pool, conn)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn open_creates_nested_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a").join("b").join("test.db");
        assert!(!nested.parent().unwrap().exists());
        let pool = super::open(nested.to_str().unwrap());
        assert!(nested.parent().unwrap().exists());
        drop(pool);
    }

    #[test]
    fn open_without_parent_dir_skips_mkdir() {
        // Single-component path has an empty parent: must not attempt mkdir.
        let pool = super::open(":memory:");
        drop(pool);
    }

    #[tokio::test]
    async fn slow_query_threshold_logs() {
        let (pool, _conn) = super::testutil::test_pool();
        super::set_slow_threshold(1);
        // sleep guarantees elapsed >= threshold -> warn branch
        super::blocking(&pool, |_c: &mut rusqlite::Connection| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            Ok::<_, String>(())
        })
        .await
        .unwrap();
        // back to zero: silent fast path
        super::set_slow_threshold(0);
        super::blocking(&pool, |c: &mut rusqlite::Connection| {
            c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn blocking_join_error_maps_to_err() {
        // a panicking closure makes the join handle fail
        let (pool, _conn) = super::testutil::test_pool();
        let out = super::blocking(&pool, |_: &mut rusqlite::Connection| -> Result<i64, String> {
            panic!("boom");
            #[allow(unreachable_code)]
            Ok(0)
        })
        .await;
        assert!(out.is_err());
    }

    #[test]
    fn open_bare_filename_skips_mkdir() {
        let _guard = std::sync::Mutex::new(());
        let _lock = _guard.lock().unwrap();
        let cwd = std::env::current_dir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        let pool = super::open("bare.db");
        drop(pool);
        std::env::set_current_dir(cwd).unwrap();
        assert!(dir.path().join("bare.db").exists());
    }

    #[tokio::test]
    async fn ping_ok() {
        let (pool, _conn) = super::testutil::test_pool();
        super::ping(&pool).await.unwrap();
    }

    /// Drift-catch: every `migrations/*.sql` file must have a matching
    /// `M::up(include_str!(...))` entry (and vice versa). Adding a file
    /// without registering it silently skips the migration on deploy.
    #[test]
    fn migrations_match_files_on_disk() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".sql"))
            .collect();
        files.sort();
        let registered: Vec<&str> = super::REGISTERED.to_vec();
        assert_eq!(files, registered, "migrations/ drifted from src/db.rs REGISTERED");
    }

    #[test]
    fn all_registered_migrations_apply_cleanly() {
        // Fresh DB must reach the latest version with every table present.
        let (pool, conn) = super::testutil::test_pool();
        let v: i64 =
            conn.query_row("SELECT user_version FROM pragma_user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v as usize, super::REGISTERED.len());
        for t in ["users", "sessions", "password_resets", "email_verifications", "jobs", "posts", "domains", "pending_domains", "assets", "ai_providers"] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?",
                    [t],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "table {t} missing after migrate");
        }
        drop(pool);
    }
}
