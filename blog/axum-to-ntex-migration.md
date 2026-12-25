---
title: We Moved SlugPost to ntex. The Same VM Got a Lot Faster.
date: 2026-12-25
category: Performance
description: On 25 December we replaced SlugPost's entire web stack — Axum out, ntex in — and rebuilt how the app talks to SQLite. Same templates, same schema, same VM: 2–4× less CPU per request, and a content path that no longer collapses under concurrency.
---

> **TL;DR** — SlugPost now runs on [ntex](https://github.com/ntex-rs/ntex), the framework that tops HTTP Arena's flagship league. Measured on identical hardware and data before/after the swap: homepage **+30% throughput at 59% less CPU per request**; post views **−63% CPU per request**, and at 512 concurrent connections the new stack is **72% faster** while the old one falls over. Zero schema migrations. Rollback is one file copy.

Nobody rewrites a working production stack for fun. Axum served SlugPost faithfully — auth flows, custom domains, AI streaming, tens of thousands of posts. It was fine.

Fine is a problem when one small VM carries ~3M requests a month ([the traffic post](/blog/traffic-and-performance) has the receipts). Every microsecond of overhead per request is headroom you don't get back, and "good enough" stacks quietly tax you forever. So when we went looking at what the fastest *serious* Rust web framework actually is in 2026, we didn't pick by vibes or GitHub stars. We picked by measurement — somebody else's, then our own.

## Choosing the fastest framework nobody talks about

The yardstick we trust most is [HTTP Arena](https://http-arena.com): 119+ frameworks, 28 test profiles, one dedicated 64-core machine, nothing self-reported. Its raw leaderboard is haunted by C++20 corridor experiments and hand-tuned specials — impressive, irrelevant. Filter it the way a production decision deserves — **Flagship tier only** (proven in production, actively maintained), **standard configuration only** (no benchmark-only tuning), and one name keeps standing at the top of every family:

**ntex.** HTTP/1.1 composite 6285 — #1 of 93. HTTP/2? #1. gRPC? #1. WebSocket? #1. Database-backed workloads? #1. Protocol compliance a perfect score across the board: HTTP/1.1 170/170, HTTP/2 146/146, Autobahn 244/244.

And the research we studied around it was blunt about the SQLite side: for maximum requests per second against SQLite, the winning stack is ntex + rusqlite done *properly* — not SQLx pools, not a thread hop per query, not one mutex for the whole process.

Skeptics welcome: we built every variant and measured before committing. Which brings us to the part that actually mattered.

## The unsexy secret: talk to SQLite the way it wants to be talked to

Framework swaps make good headlines, but the real upgrade on 25 December was not Axum→ntex. It was how the application talks to its database.

The pattern every tutorial teaches — a connection pool, `spawn_blocking` per query — is measurably wasteful for SQLite: a cached-page point lookup costs single-digit microseconds, while checking a connection out of a pool and hopping threads costs more than the query itself. Worse, funneling everything through shared connections serializes readers that WAL mode explicitly lets run in parallel.

ntex's worker model flips the shape naturally:

- **One read connection per worker thread**, created in the worker's state factory, `query_only=ON`, prepared statements cached. Queries run *inline* where the request already is — no pool, no mutex, no handoff. (Try this trick in Axum: router state must be `Send + Sync`, rusqlite's `Connection` is not `Sync`, the compiler says no. In ntex, workers are single-threaded by design, so it just… fits.)
- **One writer thread** owns the only write connection. Writes queue up (bounded — backpressure is a feature), and whatever is queued when the writer wakes runs as a single transaction with a savepoint per job. Group commit: amortize the commit across the whole batch. Replies go out only *after* COMMIT.

That last clause is scarred in. Our first cut replied inside the batch, pre-commit: every solo test passed, and under parallel load requests intermittently read a database that hadn't caught up yet — a read-your-writes race that only 287 simultaneous tests could catch. Reply-after-commit is now the invariant the whole write path is built around.

Locally, the pattern ladder looks like this (same machine, generator sharing the box — ratios are the point):

| Pattern | Point read | Write |
|---|---:|---:|
| Mutex connection + thread hop per query | ~96k req/s | ~44–48k req/s |
| Inline per-worker connection, cached statements | ~162k req/s | ~78k req/s |
| + writer queue with group commit | ~163k req/s | **~144k req/s** |

## One day, one branch, zero migrations

The migration itself: ~104 handlers re-signed onto ntex filters (domain gate → session → flash → CSRF → guards), multipart onto `ntex-multipart`, SSE streams re-framed by hand, and our hand-rolled accept loop from the [idle-connections post](/blog/idle-connections-ate-the-fds) deleted — ntex's keep-alive timeout does that job natively now. The schema didn't change by a single byte. The templates didn't change. Users won't see a different SlugPost; they'll see a faster one.

Two deliberate calls, for the record:

- **Tokio backend for now.** ntex workers are single-threaded under either runtime, so the SQLite pattern above is identical — and reqwest (AI streaming, OAuth, S3, mail) keeps working untouched. Evaluating ntex's native runtime is next season's project.
- **Panic handling changed shape.** The old styled-500 middleware couldn't survive the port (you can't clone ntex's Rc-shared request head into a catch-unwind without the router panicking). ntex's built-in `panic_handling` replaces it: a panic costs the connection, not a pretty page. Our handlers shouldn't panic — 287 tests exist to keep it that way.

## The numbers that made us sure

Same server class, same seeded database, same Markdown renderer, both binaries built `--release`, alternating ABAB rounds so order effects wash out. (Full disclosure: the new build also ships fat LTO + mimalloc — read this as the stack *as it would deploy*, which is the only comparison that matters operationally.)

**Homepage** — `GET /`, pure Sailfish HTML render, no database:

| Concurrency | Axum | ntex | Δ |
|---|---:|---:|---:|
| 128 connections | 73.6k req/s · 68.0 µs CPU/req | 95.4k req/s · 27.7 µs CPU/req | **+30% req/s, −59% CPU** |
| 512 connections | 60.3k req/s · 74.2 µs CPU/req | 75.1k req/s · 34.9 µs CPU/req | **+25% req/s, −53% CPU** |

**Content show** — `GET /bench-post`, one SQLite read + full comrak Markdown render per request:

| Concurrency | Axum | ntex | Δ |
|---|---:|---:|---:|
| 128 connections | 29.3k req/s · 294 µs CPU/req | 33.0k req/s · 109 µs CPU/req | **+12% req/s, −63% CPU** |
| 512 connections | 19.5k req/s · 454 µs CPU/req | 33.5k req/s · 107 µs CPU/req | **+72% req/s, −76% CPU** |

Look at that last row again. At 512 concurrent connections the old stack's latency balloons to 26.5 ms as its blocking pool saturates; the new stack's throughput at 512 is *identical* to its throughput at 128. Same renderer, same disk, same VM — the difference is entirely in how requests reach the database.

## What this buys SlugPost

Headroom is the product. Every fraction of CPU we just stopped burning is:

- **More posts, more AI features, more traffic** on the same small VM — the upgrade we'd otherwise have scheduled for next quarter just… evaporated.
- **Margin for the spikes** the [traffic post](/blog/traffic-and-performance) documented — crawlers, launches, a post going semi-viral at 3 a.m.
- **A simpler hot path to reason about**: reads are inline and local to a worker; writes are one queue, one transaction discipline, replies after commit. Fewer moving parts per request, fewer places for latency to hide.

And yes — we picked the smaller ecosystem on purpose. ntex has ~2.6k stars to Axum's ~28k, a commit history dominated by one maintainer, and a v4 that shipped thirteen minors in two months. If this bet goes wrong, it goes wrong there, not in throughput. We took the bet because the measurements were not close, the pattern it enables is the right one for SQLite, and the exit is cheap: the Axum codebase sits preserved on the `axum-main` branch, the previous binary is one `cp` away on the server, and the schema never moved.

In a month we'll check the Cloudflare dashboard to see if production agrees with the lab. The [traffic series](/blog/traffic-and-performance) will get its sequel either way — but we like our odds.
