---
title: 3 Million Requests, One Small VM
date: 2026-12-17
category: Performance
featured: true
description: Thirty days of Cloudflare traffic for slugpost.com: 3M requests and 55 GB transferred through one 2-vCPU VM, a cache that woke up in early December, and one post URL fetched a million times.
---

The machine itself got its own post — [One Small VM Runs All of SlugPost](/blog/infrastructure) describes the box. This one is about what hits it: thirty days of Cloudflare edge traffic for slugpost.com (the window ending 16 December 2026), straight from the dashboard.

## The month in numbers

| Metric | 30 days |
|---|---|
| Total requests | ~3M (≈100k/day) |
| Total visits | 2.52M |
| Pageviews | 2.57M |
| Data transfer at the edge | 55.08 GB |
| Bandwidth served from cache | 24.19 GB (43.91% saved) |
| Requests that reached the origin | 1.74M (30.86 GB) |
| Cache hit rate | 39.33% (blended — see below) |
| Edge 5xx rate | 0.15% |
| Origin reachability | 99.81% |
| Origin response p50 / p95 / p99 | 191 ms / 497 ms / 1.1 s |

![Cloudflare dashboard, Requests tab: 3M total requests, 55.08 GB transferred, 2.52M visits, cache hit rate and 5xx rate over the last 30 days](/public/blog-traffic-requests.png)

Traffic grew all month. Daily requests climbed from roughly 35k in mid-November to 140k–200k by mid-December (peak day ≈200k), and daily transfer from about 1 GB to 3 GB. Status codes were healthy throughout: 2.88M responses were 2xx, against 109.75k 4xx, 8.57k 3xx, and 4.36k 5xx — the 0.15% edge error rate is mostly the tail of rescans and expired links, not outages.

## Visitors, with a bot-shaped asterisk

Pageviews (2.57M) and visits (2.52M) are nearly identical — about one pageview per visit. That fits a share-link product: someone opens a slug URL, reads one post, and leaves.

![Cloudflare dashboard, Visitors tab: 2.57M pageviews and 2.52M visits, with pageviews by country](/public/blog-traffic-visitors.png)

Geography needs an asterisk the size of the chart. Pageviews by country are led by Russia (606k, 23.6%), the United States (585k, 22.8%), and China (319k, 12.4%), followed by Ukraine, Brazil, Belarus, and Kazakhstan. A large slice of that is crawlers and scrapers — search indexers and SEO bots point at sitemaps and popular posts from everywhere, and Cloudflare counts them until filtered. Read this as "where requests originate," not "where our readers live."

## Performance: the origin is not the bottleneck

Origin response time (Cloudflare to the VM) sits at **p50 191 ms, p95 497 ms, p99 1.1 s** for the month. That includes the network hop from edge to a Singapore origin; the VM itself answers most requests in well under 200 ms.

That p99 spike on 9 December — roughly 76 seconds for a day while the median barely moved — deserves its real explanation: it was not traffic, it was file descriptors. Idle keep-alive connections accumulated to ~1,010 over ~47 hours until the process hit its 1024-descriptor limit. `axum::serve` never closes an idle connection (correct per the RFC, fatal in practice: ~2% of clients and edge connections never say goodbye, ~21/hour). With every descriptor gone, both `accept()` and the SQLite pool failed — requests hung against an otherwise healthy process, while Cloudflare's cache kept the median looking innocent. We fixed it on 10 December with our own accept loop that reaps connections idle for over 120 seconds, plus a raised `LimitNOFILE=65536` as a second layer. The full postmortem is in [1,010 Idle Connections Ate the Server](/blog/idle-connections-ate-the-fds).

![Cloudflare dashboard, Performance tab: origin response percentiles, protocol and TLS mix, top paths by data transfer](/public/blog-traffic-performance.png)

Client mix tells its own story. HTTP/1.1 is still 75% of requests (2.24M), HTTP/2 is 21%, HTTP/3 only 4% — a bot-heavy client population rarely negotiates the newer protocols. TLS 1.3 and 1.2 split the rest almost evenly (1.5M vs 1.48M).

## The December cache change did the heavy lifting

The blended 39.33% cache hit rate hides a step change. Until 3 December almost everything was `Dynamic` — served uncached from the origin. After a cache-rule change in early December, hits took over: by 7 December the split was 76.69k hits against 1.05k dynamic requests for the day. "Served by Cloudflare" flipped from a minority to the majority within days, and origin traffic visibly dipped on 4 December before climbing again with overall growth. For the full month, cache served 24.19 GB and saved 43.91% of bandwidth that would otherwise have come from the VM.

![Cloudflare dashboard, Cache tab: hit rate 39.33% blended, 1.18M cached requests, 24.19 GB served from cache](/public/blog-traffic-cache.png)

Steady-state hit rate since the change is far above the 30-day blend — that is the number we watch now, not the average.

## What actually ate the bandwidth

One URL dominated everything: a single published post, *Cryptography in Practice*, accounted for **39.74 GB — 72% of all transfer** — and about **1M cached requests**. Divide one by the other and it is roughly 40 KB per hit: this was not a million humans downloading a textbook, it was automated repetition of one URL, absorbed almost entirely by cache. That is the edge doing exactly its job; without cache, one scraped URL would have been an origin problem.

The rest of the top list is familiar independently-operated-infrastructure texture: `/sitemap.xml` at 1.38 GB (crawlers re-fetching it constantly — worth longer cache headers), a couple of media images, the editor bundle, and, amusingly, our own moderation API polling itself into the top 10 by transfer. Even the defenders show up in the logs.

## Edge security, in passing

Cloudflare mitigated only 1.2k requests all month (0.04% — 990 by managed rules, 210 by browser integrity checks), with no custom-rule or rate-limit matches. Most abuse never meets a WAF rule; it dies earlier at the origin firewall or later in app-level moderation, which is the subject of [Constantly Attacked, Quietly Defended](/blog/security-and-threats).

![Cloudflare dashboard, Security tab: 1.2k mitigated requests (0.04%), managed rules and browser integrity check](/public/blog-traffic-security.png)

![Cloudflare dashboard, Origin tab: 99.81% reachability, p50 191 ms, 1.74M requests to origin](/public/blog-traffic-origin.png)

The origin numbers are the ones we lose sleep over, and they held: 99.81% reachability, 0.06% origin error rate, 1.74M requests reaching the VM against 3M at the edge.

## Caveats and what to watch next

These are raw dashboard numbers, rounded by Cloudflare and inclusive of bots. "Visits" and "pageviews" are edge counts, not verified humans; countries are IP geolocations of clients and crawlers alike; and the 30-day window straddles the December cache change, so blended averages (especially hit rate) describe two different regimes.

What we watch from here: whether the post-change cache hit rate holds as traffic grows, origin p50 drift (it crept up slightly in mid-December), and crawl politeness on the sitemap. The next scale lever for SlugPost is almost certainly more cache coverage — not a bigger VM.
