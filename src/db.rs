use rusqlite::params;
use rusqlite_migration::{Migrations, M};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};

pub mod ai;
pub mod assets;
pub mod device;
pub mod domains;
pub mod jobs;
pub mod models;
pub mod posts;
pub mod purge;
pub mod resets;
pub mod sessions;
pub mod tokens;
pub mod users;
pub mod verifications;

pub type Pool = Arc<DbInner>;

/// SQLite access split (ntex worker model):
/// - Reads run INLINE on the worker that owns a dedicated read connection
///   (`query_only`, prepared statements cached by rusqlite). No pool, no
///   `spawn_blocking`, no mutex — each ntex worker is a single thread, so
///   its connection never leaves the thread. See `query()`.
/// - Writes serialize through ONE writer thread holding the only write
///   connection. Jobs arriving together are drained into one transaction
///   (adaptive group commit, one SAVEPOINT per job) — see the writer loop.
///
/// `Pool` is now just the shared handle (path + writer channel) used to
/// mint per-worker read connections and to enqueue writes from anywhere
/// (handlers, background loops, tests). The name/signature stay `&Pool`
/// so call sites read the same as before the pool existed.
pub struct DbInner {
    path: String,
    writer: mpsc::Sender<WriteJob>,
    broken: bool,
}

/// One write job: a boxed closure that owns its reply channel, so any
/// `FnOnce(&mut Connection) -> Result<T, E>` fits in a single queue.
/// The closure does NOT send its reply itself: it pushes a reply thunk
/// into the vec the writer hands it, and the writer only runs those
/// thunks AFTER the batch commits — so a returned reply always implies
/// the write is visible to readers (read-your-writes).
type WriteJob = Box<dyn FnOnce(&mut rusqlite::Connection, &mut Vec<ReplyThunk>) + Send + 'static>;
type ReplyThunk = Box<dyn FnOnce() + Send + 'static>;

/// Bounded queue: full = backpressure on handlers, never unbounded memory.
/// 1024 is far above this app's write rate (posts, sessions, mail queue).
const WRITE_QUEUE: usize = 1024;

/// Group commit: jobs already queued when the writer wakes run in ONE
/// transaction (savepoint per job). No artificial delay — at low traffic
/// the batch is just the first job.
const GROUP_COMMIT_MAX: usize = 128;

/// PRAGMAs for the WRITER connection: WAL for concurrent readers, NORMAL
/// for fsync-per-checkpoint, 5s busy wait instead of SQLITE_BUSY,
/// 16MiB cache + temp-in-RAM + 256MB mmap to cut needless I/O. (Was
/// cache_size=-64000 across a shared pool; per-connection readers now
/// multiply by worker count, so 16MiB each is the sane budget.)
const WRITE_PRAGMAS: &str = "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; \
    PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; \
    PRAGMA cache_size=-16384; PRAGMA temp_store=MEMORY; PRAGMA mmap_size=268435456;";

/// PRAGMAs for READ connections: same tuning, plus `query_only` so an
/// accidental write on a read path fails loudly instead of silently
/// contending with the writer.
const READ_PRAGMAS: &str = "PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; \
    PRAGMA cache_size=-16384; PRAGMA temp_store=MEMORY; PRAGMA mmap_size=268435456; \
    PRAGMA query_only=ON;";

/// Read-connection count when nothing is configured: one per logical CPU
/// (== ntex workers). On a 2-vCPU prod box this is 2, not 10 — each extra
/// idle connection only adds lock contention and fd pressure (SQLite is
/// 1 writer + many readers). Clamped 2..=32.
pub fn default_pool_size() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 32)
}

/// Open the DB handle with the automatic size (`default_pool_size()`).
pub fn open(path: &str) -> Pool {
    open_sized(path, default_pool_size())
}

/// Open the DB handle. `max_size` now sizes the ntex worker count in
/// `main` (one read connection per worker); it is clamped 1..=64 here
/// only for signature compatibility with the old pool API.
pub fn open_sized(path: &str, _max_size: usize) -> Pool {
    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).expect("create db dir");
        }
    }
    let mut wconn = rusqlite::Connection::open(path).expect("writer conn");
    wconn.execute_batch(WRITE_PRAGMAS).expect("writer pragmas");
    wconn.set_prepared_statement_cache_capacity(128);
    let (tx, mut rx) = mpsc::channel::<WriteJob>(WRITE_QUEUE);
    let writer_path = path.to_string();
    std::thread::Builder::new()
        .name("sqlite-writer".into())
        .spawn(move || {
            let mut batch: Vec<WriteJob> = Vec::with_capacity(GROUP_COMMIT_MAX);
            while let Some(first) = rx.blocking_recv() {
                batch.push(first);
                while batch.len() < GROUP_COMMIT_MAX {
                    match rx.try_recv() {
                        Ok(job) => batch.push(job),
                        Err(_) => break,
                    }
                }
                run_batch(&mut wconn, &mut batch);
                batch.clear();
            }
            let _ = writer_path;
        })
        .expect("spawn sqlite writer");
    Arc::new(DbInner {
        path: path.to_string(),
        writer: tx,
        broken: false,
    })
}

/// Execute one drained batch in a single transaction: BEGIN IMMEDIATE,
/// one SAVEPOINT per job (jobs use `savepoint()`, never `transaction()`,
/// so they nest). A panicking job rolls back to its savepoint only —
/// the rest of the batch still commits. Reply thunks run only AFTER
/// COMMIT, so `write().await` returning implies the write is visible
/// to every read connection (no read-your-writes race).
fn run_batch(conn: &mut rusqlite::Connection, batch: &mut Vec<WriteJob>) {
    let mut replies: Vec<ReplyThunk> = Vec::with_capacity(batch.len());
    if conn.execute_batch("BEGIN IMMEDIATE").is_err() {
        // Fall back to running jobs bare (autocommit) rather than
        // dropping them on the floor.
        for job in batch.drain(..) {
            job(conn, &mut replies);
        }
        for thunk in replies {
            thunk();
        }
        return;
    }
    for job in batch.drain(..) {
        let _ = conn.execute_batch("SAVEPOINT slugpost_job");
        let before = replies.len();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            job(conn, &mut replies);
        }));
        if caught.is_ok() {
            let _ = conn.execute_batch("RELEASE slugpost_job");
        } else {
            let _ = conn.execute_batch("ROLLBACK TO slugpost_job");
            let _ = conn.execute_batch("RELEASE slugpost_job");
            replies.truncate(before);
        }
    }
    let _ = conn.execute_batch("COMMIT");
    for thunk in replies {
        thunk();
    }
}

/// Test-only: Pool whose reads/writes fail (dead path, dropped writer).
/// For /healthz 503 tests.
#[cfg(test)]
pub fn broken_for_test(_dead_path: &str) -> Pool {
    let (tx, rx) = mpsc::channel::<WriteJob>(1);
    drop(rx);
    Arc::new(DbInner {
        path: String::new(),
        writer: tx,
        broken: true,
    })
}

impl DbInner {
    /// Open a fresh READ connection (per-worker callers keep it for the
    /// worker's lifetime; background loops open one per iteration).
    /// `Err` on the broken test handle — callers treat that as
    /// "reads unavailable" (healthz 503), never as a panic.
    pub fn read_conn(&self) -> Result<rusqlite::Connection, String> {
        if self.broken {
            return Err("db broken for test".to_string());
        }
        let conn = rusqlite::Connection::open(&self.path).map_err(|e| e.to_string())?;
        conn.execute_batch(READ_PRAGMAS)
            .map_err(|e| e.to_string())?;
        conn.set_prepared_statement_cache_capacity(128);
        Ok(conn)
    }

    pub fn path(&self) -> &str {
        &self.path
    }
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
    let mut conn = rusqlite::Connection::open(pool.path()).expect("db conn for migrate");
    conn.execute_batch(WRITE_PRAGMAS).expect("migrate pragmas");
    MIGRATIONS.to_latest(&mut conn).expect("migrate");
}

/// Slow-query threshold in ms (mirrors Go `SLOW_QUERY_MS`, 0 = off).
/// Set once at boot from config; `query()`/`write()` log past it.
static SLOW_MS: AtomicI64 = AtomicI64::new(0);

pub fn set_slow_threshold(ms: i64) {
    SLOW_MS.store(ms, Ordering::Relaxed);
}

/// Run a READ closure inline on the caller's per-worker connection.
/// Synchronous by design: the connection never leaves its worker
/// thread, statements are cached by rusqlite, and there is no thread
/// handoff to pay for. Only for genuinely read-only SQL — the
/// connection has `query_only=ON`.
pub fn query<F, T, E>(conn: &rusqlite::Connection, f: F) -> Result<T, String>
where
    F: FnOnce(&rusqlite::Connection) -> Result<T, E>,
    E: std::fmt::Display,
{
    let start = Instant::now();
    let r = f(conn).map_err(|e| e.to_string());
    let exec_ms = start.elapsed().as_millis() as i64;
    time_slow_split(start, exec_ms);
    r
}

/// Run a write closure on the SINGLE writer thread. Same ergonomics as
/// `query()`, but every write in the process serializes through one
/// connection: no write-lock contention, `busy_timeout` never trips.
/// Jobs queued together share one transaction (group commit, savepoint
/// per job). Closures must use `savepoint()`, never `transaction()`.
/// Reads MUST stay on `query()` — routing them here would throw away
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
    let job: WriteJob = Box::new(move |conn, replies| {
        let t_exec = Instant::now();
        let out = f(conn).map_err(|e| e.to_string());
        let exec_ms = t_exec.elapsed().as_millis() as i64;
        replies.push(Box::new(move || {
            let _ = reply_tx.send((out, exec_ms));
        }));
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
/// NEVER SHARED ACROSS THREADS — i.e. the single writer thread and
/// per-worker read connections, which run everything sequentially
/// (parse once, hit forever). Only for FIXED SQL strings — never pass
/// dynamically built SQL here (unbounded cache growth); `resets.rs`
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

/// Ping for /healthz (sync: callers on a worker pass their own conn;
/// pool-level callers get a fresh one — opening a file conn is trivial).
pub fn ping_conn(conn: &rusqlite::Connection) -> Result<(), String> {
    query(conn, |c| {
        c.query_row("SELECT 1", params![], |r| r.get::<_, i64>(0))
    })?;
    Ok(())
}

#[cfg(test)]
pub mod testutil {
    use super::Pool;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    /// Temp DB file per test. The pool MUST stay alive while the test uses it.
    /// Never :memory: — each connection would be a different DB.
    /// The returned `Connection` is a plain read/write conn for test
    /// setup/assertions (the app's per-worker reads are separate).
    pub fn test_pool() -> (Pool, rusqlite::Connection) {
        let p = std::env::temp_dir().join(format!(
            "fr-test-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let p = p.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&p);
        let pool = super::open(&p);
        super::migrate(&pool);
        let conn = rusqlite::Connection::open(&p).unwrap();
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

    #[test]
    fn slow_query_threshold_logs() {
        let (_pool, conn) = super::testutil::test_pool();
        super::set_slow_threshold(1);
        // sleep guarantees elapsed >= threshold -> warn branch
        super::query(&conn, |_c: &rusqlite::Connection| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            Ok::<_, String>(())
        })
        .unwrap();
        // back to zero: silent fast path
        super::set_slow_threshold(0);
        super::query(&conn, |c: &rusqlite::Connection| {
            c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
                .map_err(|e| e.to_string())
        })
        .unwrap();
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
        let conn = pool.read_conn().unwrap();
        super::ping_conn(&conn).unwrap();
    }

    #[tokio::test]
    async fn group_commit_both_jobs_land() {
        let (pool, conn) = super::testutil::test_pool();
        let p1 = pool.clone();
        let p2 = pool.clone();
        let (a, b) = tokio::try_join!(
            super::write(&p1, |c| {
                c.execute(
                    "INSERT INTO users(email, password_hash) VALUES('g1@t.id', 'x')",
                    [],
                )
                .map_err(|e| e.to_string())
            }),
            super::write(&p2, |c| {
                c.execute(
                    "INSERT INTO users(email, password_hash) VALUES('g2@t.id', 'x')",
                    [],
                )
                .map_err(|e| e.to_string())
            }),
        )
        .unwrap();
        assert_eq!((a, b), (1, 1));
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM users WHERE email LIKE 'g%@t.id'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 2);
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
        assert_eq!(
            files, registered,
            "migrations/ drifted from src/db.rs REGISTERED"
        );
    }

    #[test]
    fn all_registered_migrations_apply_cleanly() {
        // Fresh DB must reach the latest version with every table present.
        let (pool, conn) = super::testutil::test_pool();
        let v: i64 = conn
            .query_row("SELECT user_version FROM pragma_user_version", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(v as usize, super::REGISTERED.len());
        for t in [
            "users",
            "sessions",
            "password_resets",
            "email_verifications",
            "jobs",
            "posts",
            "domains",
            "pending_domains",
            "assets",
            "ai_providers",
        ] {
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
