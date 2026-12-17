---
title: 1,010 Idle Connections Ate the Server
date: 2026-12-17
category: Performance
description: On 9 December our p99 latency spiked to 76 seconds while the CPU sat idle. The culprit was not load — it was ~1,010 keep-alive connections that never closed, quietly eating every file descriptor the process had.
---

[The traffic post](/blog/traffic-and-performance) shows the spike plainly: on 9 December 2026 the origin p99 line jumps to roughly 76 seconds for a day, while the median does not move. It looks like a load problem. It was the opposite — and entirely self-inflicted: a beginner's mistake from the first Rust deploy week, trusting a framework default ("the server handles keep-alive") as if it were an operations plan. The server was mostly *idle*, holding connections it had forgotten to close, until it could no longer accept anything new.

## The leak was polite

HTTP keep-alive lets a client hold a connection open and reuse it for the next request. That is normally a favour to both sides. The problem is the goodbye: a client (or an edge connection) may simply never close idle connections — no FIN, no RST, nothing. `axum::serve` waits for the next request on such a connection indefinitely. Per the RFC that behaviour is defensible; in production it is a slow leak.

In our run-up to 9 December it leaked at roughly 21 connections an hour — about 2% of clients and edge connections that never said goodbye. Do the arithmetic over ~47 hours and you arrive at ~1,010 idle connections, which is to say: every file descriptor the process had, under the default 1024 limit. Each idle socket is a descriptor; so are the listener, the database files, and the logs we still needed.

## What "full" actually looks like

Once the descriptors ran out, two things failed at once:

- `accept()` failed — new connections could not be taken in.
- The SQLite pool failed — opening or touching database files needs descriptors too.

Every origin request hung. The process itself was perfectly healthy: low CPU, low memory, happily doing nothing. And the dashboard told a confusing story — the median stayed at ~182 ms because most traffic was being served from Cloudflare's cache and the requests that did complete were still fast. Only the p99 tail told the truth. Averages hide resource exhaustion; percentiles, eventually, confess.

## Fix one: reap idle connections in the app (`4b07b38`, 10 December)

We stopped using `axum::serve` directly and wrote our own accept loop (`src/serve.rs`) that mirrors it — automatic HTTP/1 + HTTP/2, `ConnectInfo` injection, graceful shutdown drain — with one addition: a connection that stays idle past the deadline is dropped. Dropping a merely *idle* keep-alive connection is safe; the client reconnects, which costs a handshake. Hanging forever costs the server.

A regression test holds a real idle TCP connection open and asserts the server closes it, so the behaviour cannot silently regress.

## Fix two: raise the ceiling — but know what it buys (`LimitNOFILE=65536`)

The systemd unit now also carries `LimitNOFILE=65536`. That is a second layer, not the fix: with 65k descriptors the same leak would simply take ~80 days instead of ~2 to fill the process. Raising a limit without closing the leak converts a two-day incident into a quarterly mystery. Both layers matter — the app-level reap stops the bleeding, the raised limit buys headroom for genuine connection growth.

## The fix broke something else — so we refined it (17 December)

The first version capped a connection's *total lifetime* at 120 seconds. That killed legitimate long AI generations on `/publish`, which can stream for minutes. Timeout values are not interchangeable: a lifetime cap punishes activity, and connection reuse means one keep-alive socket can legitimately serve many requests.

The current code uses an **idle deadline** instead: 120 seconds since the last request *started* (`MAX_CONN_AGE` in `src/serve.rs`), extended by every new request — and by 420 seconds for `/api/ai/*` routes whose generations legitimately run long (their SSE streams also emit a 15-second keepalive comment during silent model reasoning). Idle hoarders still disappear within minutes; busy connections are left alone.

## What we watch now

- Open descriptor count for the process, treated as a first-class metric alongside CPU and RAM.
- Idle socket accumulation by connection age, not just total connections.
- Framework defaults as production decisions: "the library handles keep-alive" is not an operations plan.
- Connection *churn* in load tests — request-per-second tests rarely simulate clients that never hang up.

The machine described in [One Small VM Runs All of SlugPost](/blog/infrastructure) did not run out of CPU, memory, or bandwidth in December. It ran out of small integers: file descriptors. That is fixed now, in two layers, with a regression test — and the p99 line has stayed flat since.
