---
title: We Replaced Axum with ntex — and the Database Was the Point
date: 2026-12-25
category: Performance
description: SlugPost moved from Axum to ntex on 25 December. The headline number is a framework swap; the real work was how SQLite is talked to — per-worker read connections, one writer thread, and group commit. Measured before/after inside.
---

SlugPost has run on Axum since the Rust rewrite. On 25 December we replaced the entire web stack with [ntex](https://github.com/ntex-rs/ntex) — same templates, same schema, same flows, zero migrations — and measured the difference on the two hottest paths we have: the homepage (pure HTML render, no database) and a post view (one database read plus a full Markdown render).

The short version: **2.5–4× less CPU per request**, and the content path no longer falls over when concurrency climbs. The long version is below, including the parts that were our fault.

## Why revisit the stack at all?

The [traffic post](/blog/traffic-and-performance) established the premise: ~3M requests a month through one small VM. At that scale the question is never "is it fast enough today" but "how much headroom does each request leave us." Our October research spilled into a standing question — if we rebuilt the HTTP layer today, which framework actually leads, measured by someone else?

The best public yardstick we found is [HTTP Arena](https://http-arena.com): 119 flagship/emerging frameworks, 28 test profiles, one dedicated 64-core machine, results updated 2026-12-23. Read naively, the leaderboard is dominated by C++ and experimental Rust frameworks nobody should bet a production site on. So we filtered the way we'd actually decide: **Flagship tier only** (production-proven, actively maintained), **standard configuration only** (no hand-tuned benchmark specials), and then we looked at who is left standing.

At the top of that filtered list sits ntex (Rust): HTTP/1.1 composite 6285, #1 of 93 in its league, and the same #1 spot in HTTP/2, gRPC, WebSocket and database families. Its protocol compliance is also unblemished — HTTP/1.1 170/170, HTTP/2 146/146, Autobahn WebSocket 244/244. The recommendation stack from the Arena-adjacent research we studied was blunt about it: for maximum requests-per-second against SQLite, choose **ntex + rusqlite** — not SQLx pools, not `spawn_blocking` per query, not one mutex-wrapped connection for the whole process.

We were skeptical enough to build all three variants (ntex/axum × naive/optimal SQLite) and measure. That research is the first half of this post; the migration is the second.

## The SQLite lesson (the part that actually mattered)

Our Axum stack already had a single-writer thread for writes. Reads went through a connection pool on Tokio's blocking pool: check a connection out of r2d2, run the query on a blocking thread, hand the result back. That is the pattern every tutorial teaches, and it is measurably wasteful for SQLite point reads:

- A pooled checkout plus a thread handoff costs more than the query itself. A cached-page SQLite point lookup is single-digit microseconds; the handoff to another thread is not.
- One shared connection (or a mutex around one) serializes readers that WAL mode explicitly allows to run concurrently.

The optimal shape for ntex's worker model is almost the inverse:

- **One read connection per worker thread**, created inside the worker's state factory, opened with `PRAGMA query_only=ON`, prepared statements cached. Queries run *inline* on the worker — the connection never leaves its thread, so no pool, no mutex, no handoff. ntex workers are single-threaded runtimes, so an `Rc<Connection>` is sound there; in Axum the same trick doesn't even compile, because router state must be `Send + Sync` and rusqlite's `Connection` is not `Sync`.
- **One writer thread** owns the only write connection. Writes enter a bounded queue; whatever is already queued when the writer wakes runs as one `BEGIN IMMEDIATE` transaction with a savepoint per job ("group commit"), and replies are sent only **after** COMMIT.

That last detail earned its keep during the migration: our first implementation replied to each job *inside* the batch, before commit. Solo tests passed; under parallel load, requests intermittently read state that wasn't visible yet — a textbook read-your-writes race that only showed up when 287 tests ran at once. Moving the replies to after COMMIT fixed the flakiness and is now the design's defining invariant.

Measured locally (same machine, generator sharing the box — absolute numbers are not the point, the ratios are):

| Pattern | Point read | Write |
|---|---:|---:|
| Mutex connection + `spawn_blocking` per query | ~96k req/s | ~44–48k req/s |
| Inline per-worker connection, cached statements | ~162k req/s | ~78k req/s |
| + single writer queue with group commit | ~163k req/s | **~144k req/s** |

## The migration itself

Mechanically, the port was large but boring: ~104 handlers changed signature, middleware became ntex filters (domain gate → session → flash → CSRF → guards, still carrying per-request data in extensions), SSE streams are now manually framed `data:` bytes instead of Axum `Event`s, multipart moved to `ntex-multipart`, and our hand-written accept loop from the [idle-connections post](/blog/idle-connections-ate-the-fds) was deleted — ntex's `HttpServiceConfig` keep-alive timeout (120s idle, 420s write) does that job natively.

Two judgment calls worth recording:

- **Runtime backend: Tokio, for now.** ntex workers are single-threaded LocalSet runtimes under either backend, so the SQLite pattern above works identically. The Tokio backend keeps reqwest (AI streaming, OAuth, S3, mail) working without a rewrite of every outbound integration. A native-backend evaluation — replacing reqwest with ntex's client — is a separate project.
- **Panic recovery changed shape.** The old tower `CatchPanicLayer` could not be ported as-is: catching a panic around `next.call` requires holding a cloned request, and ntex's request head is Rc-shared — the router then panics writing match-info into a head with two owners. We dropped the styled-500 middleware and enabled ntex's `panic_handling` instead. A handler panic now costs you the connection, not a pretty page. We consider that acceptable (handlers should not panic; the test suite is the net), but it is a real behavioural difference.

Transaction sites that called `transaction()` were converted to `savepoint()` so jobs nest inside the writer's batch transaction. The schema did not change at all — no migrations, no data migration, rollback is literally swapping the previous binary back.

## Before/after, measured on SlugPost itself

Both binaries built `--release`, same seeded database file (one published Markdown post), `DB_POOL_SIZE=4` on both sides, `wrk` for 15s per run, two alternating rounds. (The new build also enables fat LTO + mimalloc, so read this as "stack as it would ship," not a pure framework isolation.)

**Homepage** — `GET /`, static Sailfish render, no database:

| Concurrency | Axum | ntex | Δ |
|---|---:|---:|---:|
| 128 connections | 73.6k req/s · 68.0 µs CPU/req | 95.4k req/s · 27.7 µs CPU/req | +30% req/s, −59% CPU |
| 512 connections | 60.3k req/s · 74.2 µs CPU/req | 75.1k req/s · 34.9 µs CPU/req | +25% req/s, −53% CPU |

**Content show** — `GET /bench-post`, one SQLite read + full comrak Markdown render per request, no caching on either side:

| Concurrency | Axum | ntex | Δ |
|---|---:|---:|---:|
| 128 connections | 29.3k req/s · 294 µs CPU/req | 33.0k req/s · 109 µs CPU/req | +12% req/s, −63% CPU |
| 512 connections | 19.5k req/s · 454 µs CPU/req | 33.5k req/s · 107 µs CPU/req | **+72% req/s, −76% CPU** |

The content number at high concurrency is the one we care about: the Axum version's latency balloons to 26.5 ms as the blocking pool saturates, while the ntex version's throughput at 512 connections is the same as at 128. Same Markdown renderer, same bytes on disk — the difference is entirely in how requests reach the database.

## The trade-offs we accepted, eyes open

ntex is not the safe choice on paper. It has ~2.6k GitHub stars against Axum's ~28k, its commit history is dominated by a single maintainer, v4 shipped thirteen minor releases in its first two months, and the newest patch didn't even build on docs.rs the day we looked. Downloads over the last 30 days differ by three orders of magnitude. If this migration goes wrong, it will probably go wrong there — in ecosystem, not in throughput.

What we bought for that risk: a measurably leaner request path, a SQLite access pattern that finally matches how the database wants to be talked to, and a framework whose worker model makes the fast path the natural path instead of a workaround. The Axum codebase is preserved on the `axum-main` branch, the previous binary sits on the server as `server.prev`, and rolling back is one `cp` away.

We'll know in a month of real traffic whether the CPU headroom shows up in the Cloudflare dashboard the way the local numbers promise. The [traffic post](/blog/traffic-and-performance) series will get a follow-up either way.
