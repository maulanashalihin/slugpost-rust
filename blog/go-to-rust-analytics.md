---
title: Go to Rust, Honestly: What the Analytics Say
date: 2026-12-17
category: Performance
description: We replaced the Go app (slugpost-v2) with a Rust rewrite in early December. Two weeks of Cloudflare analytics on each side — normalized per day, confounders included — show doubled traffic, less origin load, and latency that did not improve. Here is the honest table.
---

In early December we replaced SlugPost's Go application (`slugpost-v2`, BadgerDB and all) with the Rust rewrite described in [One Small VM Runs All of SlugPost](/blog/infrastructure): one axum binary, SQLite, Sailfish templates compiled in. The migration itself was fast — the Rust codebase was scaffolded on 1 December, and the Badger→SQLite importer landed in the Go repo on 5 December for the cutover.

So: did the analytics notice? Yes — but not in the direction a rewrite announcement would prefer, and mostly not because of the language. Here are the two windows, with their caveats up front.

## The windows are not twins

- **Before (Go):** 17 Nov – 1 Dec 2026, 15 days, ending before the cutover.
- **After (Rust):** 5 – 17 Dec 2026 (~12.8 days, captured on the evening of the 17th so the last day is partial), starting the morning of the cutover itself — the SQLite database and systemd unit were created on the server at 00:09–00:10 on 5 December. This window is Rust from its first minutes.

Totals therefore cannot be compared raw; everything below is **per day**. Two further confounders dwarf the language variable: traffic more than doubled between the windows, and Cloudflare's cache behaviour flipped in early December (see below). Treat this as an operations report, not a benchmark. A benchmark would need both binaries under identical cache rules and synthetic load — the Go repo still exists for exactly that future exercise.

![Cloudflare Requests tab, Go window: 1.02M requests, 9.79% cache hit rate, 0.05% 5xx](/public/blog-migration-go-requests.png)

![Cloudflare Requests tab, Rust window: 1.76M requests, 60.46% cache hit rate, 0.16% 5xx](/public/blog-migration-rust-requests.png)

## The normalized table

| Per day | Go (15d) | Rust window (~12.8d) | Change |
|---|---:|---:|---:|
| Requests | 68.0k | 137.8k | **+103%** |
| Visits | 50.9k | 123.7k | **+143%** |
| Pageviews | 52.4k | 125.3k | **+139%** |
| Edge transfer | 1.38 GB | 2.34 GB | +70% |
| Requests reaching origin | 58.9k | 51.4k | **−13%** |
| Origin transfer | 1.22 GB | 0.66 GB | **−46%** |
| Cache hit rate | 9.79% | 60.46% | ×6.2 |
| Origin p50 | 180 ms | 371 ms | +106% |
| Origin p95 | 431 ms | 542 ms | +26% |
| Origin p99 | 918 ms | 1.5 s | +63% |
| Edge 5xx rate | 0.05% | 0.16% | ×3.2 |
| Origin reachability | 99.97% | 99.69% | −0.28pt |
| Mitigated/day (edge) | 53 | 29 | −46% |

## What actually changed

**Demand doubled; the origin saw less of it.** Daily requests doubled and visits more than doubled — driven by crawler and referral mix, not by the rewrite (pageviews by country shifted hard: the US went from 14% to 29% of pageviews, China from 4% to 16%, Russia from 33% down to 18%). Yet requests reaching the origin *fell* 13% per day and origin bytes fell 46%, because the edge started serving the majority of traffic.

**The cache flip is the biggest line in the table — and it is not Rust.** In the Go window, 867k of 1.02M requests were `Dynamic` (cache hit rate 9.79%, bandwidth saved 11.21%). From the cutover onward, Cloudflare's rules answered from cache instead: 1.07M hits in under thirteen days, 60.46% hit rate, 71.89% of bandwidth saved, and `Dynamic` traffic collapsed to 67k. Landing/static pages became edge-cacheable with bounded `s-maxage` instead of blanket dynamic responses. Any reader crediting "Rust speed" for the origin relief is crediting a Cloudflare rule change that happened to land in the same week.

![Cloudflare Cache tab, Go window: 9.79% hit rate, 867k dynamic requests, 2.32 GB from cache](/public/blog-migration-go-cache.png)

![Cloudflare Cache tab, Rust window: 60.46% hit rate, 1.07M cached requests, 21.5 GB from cache](/public/blog-migration-rust-cache.png)

**Latency got worse on paper — and the incident is only part of it.** Origin p50 rose 180 → 371 ms, p95 431 → 542 ms, response-wait 211 → 379 ms. The 9 December file-descriptor incident ([1,010 Idle Connections Ate the Server](/blog/idle-connections-ate-the-fds)) explains the p99 spike line, but a one-day tail event does not move a ~13-day median by itself; the p50 line is already ~327 ms by 8 December and stays there. Traffic volume, a different request mix (more builder/AI surface), and a SQLite-backed origin under double load are all in the regression — the dashboard cannot apportion them, and we will not pretend otherwise.

Separating the incident from the trend: in the post-fix window (11–17 December, after the 10 December deploy) the tail recovered — p99 back to **812 ms** (below the Go window's 918 ms), p95 at 533 ms, origin reachability 99.83%, error rate 0.14%, and average response-wait back to 218 ms (Go: 211 ms). But the median did not revert: p50 sits at **407 ms**, higher than the full Rust window's 371 ms. The fd incident explains the p99 spike and part of the 5xx rate; it does not explain the p50 gap, which is the steady-state cost of a SQLite-backed origin under doubled traffic. That distinction is exactly why the post-incident slice matters.

![Cloudflare Origin tab, post-incident Rust window (11-17 Dec): p50 407 ms, p99 812 ms, 99.83% reachability](/public/blog-migration-rust-postincident-origin.png)

![Cloudflare Performance tab, Go window: origin p50 180 ms, p95 431 ms, p99 918 ms](/public/blog-migration-go-performance.png)

![Cloudflare Performance tab, Rust window: origin p50 371 ms, p95 542 ms, p99 1.5 s, with the 9 December spike](/public/blog-migration-rust-performance.png)

**Reliability was mixed, availability held.** Origin reachability stayed high (99.97% → 99.69%) and the site never went dark during the cutover. But the 5xx rate tripled (0.05% → 0.16%, 470 → 2.86k requests) — the fd incident's hang is in that number. Edge mitigations halved per day, which says more about scanner weather than either codebase.

![Cloudflare Origin tab, Go window: 99.97% reachability, 883.98k requests to origin, p50 180 ms](/public/blog-migration-go-origin.png)

![Cloudflare Origin tab, Rust window: 99.69% reachability, 656.81k requests to origin, p50 371 ms](/public/blog-migration-rust-origin.png)

One constant across both windows: the same published post (*Cryptography in Practice*) dominated transfer — 14.56 GB of 20.67 GB before (70%), 21.34 GB of 29.9 GB after (71%) — automated repetition absorbed by the edge in both regimes. The infrastructure changed around it; the internet's behaviour did not.

## So, was the migration worth it?

The honest answer from analytics alone: **unproven as a performance win, proven as an operational one.** The original Go app was not slow — 180 ms p50 at 68k requests/day is respectable, and nothing in this data shows the Rust binary outrunning it. What the rewrite bought is harder to graph: type-checked templates, a single statically compiled binary with no runtime to babysit, SQLite replacing Badger with one-writer semantics we control, and a codebase we could harden (connection reaping, upload quotas) in one language. The measurable wins of December — origin relief, cache coverage — came from edge rules and incident fixes that either stack would have needed.

**The storage trade was deliberate, and latency is where we paid for it.** Badger is a genuinely good embedded engine: LSM-backed and multithreaded, with concurrent readers and writers — part of why the Go app's numbers look the way they do (the dashboard cannot apportion how much). What it will not give you is *control*: Badger holds an exclusive lock, so no second process can open the database while the app runs. Inspecting it, backing it up live, or replicating it means stopping the app and copying its files. SQLite inverts the trade: WAL mode allows concurrent readers through a pool (writes are serialized through our single writer thread, which is a real constraint under write-heavy load), the database is an ordinary file any tool can open with SQL while the app serves traffic, and [Litestream](https://litestream.io) replicates it continuously to Wasabi with seconds-level RPO — offsite disaster recovery as a side effect of the file format. We knowingly spent some read/write latency to buy a database we can open, inspect, back up, and restore without downtime. On a one-person operation, that control is the feature.

Rendering moved the other way. Sailfish compiles templates into typed Rust code at build time — struct fields checked by the compiler, output written directly, no template parsing or reflection per request — and each page (layout plus partials) is assembled server-side in one pass inside the same binary. That does not make a SQLite query faster, but it makes the slice of response time spent *rendering* cheaper, compensating in-process for part of what the storage trade gave back. One honest limit: Cloudflare only measures total response wait, so the dashboard cannot split render milliseconds from query milliseconds. "SSR got cheaper while queries got dearer" is an architectural statement, not a measured attribution — and the fact that p50 rose anyway tells you the regression lives outside the template engine.

And the cutover itself was smooth in the way that matters most to users: **nothing was lost and nothing looked different.** A one-shot Badger→SQLite importer carried accounts, posts, and domains across; URLs and slugs kept working — the same top post dominates both windows above — and the SSR templates were ported faithfully, so the site a reader saw on the Go stack is the site they saw the next morning on Rust: same layout, same flows, no redesign to relearn. "Smooth" should not be inflated into "incident-free" — the file-descriptor spike four days later was ours — but the switch itself cost zero data and zero visual change. Users kept their site; only the engine underneath changed.

The next honest comparison is a benchmark, not a dashboard: same cache regime, same machine, both binaries, synthetic load with connection churn. Until then, the fairest summary of the migration from Cloudflare's own numbers is the table above — doubled demand absorbed, origin load down, latency up for reasons we are still carrying openly, and availability intact throughout.
