---
title: One Small VM Runs All of SlugPost
date: 2026-12-17
category: Infrastructure
description: A 2-vCPU Tencent Cloud VM in Singapore, one Rust binary, one SQLite file, and Cloudflare in front — the entire SlugPost infrastructure, deliberately boring.
---

SlugPost runs on a single small virtual machine. No Kubernetes, no managed database, no load balancer array — one box, one process, one SQLite file. This post describes exactly what that box is and which services surround it.

## The box

- **Provider:** Tencent Cloud VM, Singapore region
- **Shape:** 2 vCPU (Intel Xeon Gold 6133), 3.6 GiB RAM
- **Disk:** 59 GB, a little over half used
- **OS:** Ubuntu 24.04 LTS, nineteen weeks of uptime when this was written

Service footprint, measured in December 2026. Memory is systemd cgroup usage at snapshot time; idle CPU was near zero for every row:

| Service | Memory | Disk | Role |
|---|---:|---:|---|
| `slugpost-rust` | ~540 MiB | 77 MB + 336 MB DB | Main app (9 tasks) |
| `litestream` | ~33 MiB | — | DB replication to Wasabi |
| `asset-slugpost` | ~11 MiB | 18 MB | Static companion |
| [`fondasi`](https://demo-go.fondasi.dev) | ~11 MiB | — | Side project (Go) |
| [`fondasi-rust`](https://demo-rust.fondasi.dev) | ~7 MiB | — | Side project (Rust) |
| [`trends`](https://trends.slugpost.com) | ~44 MiB | — | Side project |

The database directory at snapshot time held a 291 MB database and a 41 MB WAL; systemd journals take another 155 MB of disk. Those numbers drift; the point is the distance to every ceiling.

The same VM also hosts a few of my other small side projects, which is why the firewall rules are written per-port and per-service rather than "open the web ports and done."

## The application

Everything user-facing is one Rust binary — axum for HTTP, SQLite (WAL mode) for storage, Sailfish templates compiled into the binary — running under its own systemd unit. A tiny companion service (`asset-slugpost`) serves static assets alongside it.

SQLite gets an unfair reputation at small scale, so SlugPost treats it carefully: a single writer thread serializes every write, and the read pool is sized to the CPU count (two readers on this box, not ten idle connections fighting over one lock). Schema migrations are embedded in the binary, so a deploy is literally one file swap.

## Networking

Public traffic terminates at **Cloudflare** (DNS + proxy). The origin itself is locked down at the host firewall: ports 80 and 443 only accept connections from Cloudflare's published IP ranges — 15 IPv4 and 7 IPv6 ranges, synced from Cloudflare's own lists. Someone who finds the origin IP and knocks directly gets a silent kernel drop; there is no process on the other end to talk to.

Because all real traffic arrives from Cloudflare, the app trusts proxy headers (`CF-Connecting-IP`) only when explicitly configured, which is what keeps per-IP rate limiting honest — without it, every visitor on Earth would share one rate-limit bucket belonging to Cloudflare's edge.

## Data, media, and mail

- **Database:** one SQLite file, continuously replicated off-box with Litestream to S3-compatible storage, plus a pre-deploy snapshot before every update (three kept). There is deliberately no scheduled local backup cron — a dump on the same disk as the database is not disaster recovery, and a quiet cron is one more silent-failure surface.
- **Media:** user uploads live on Wasabi (S3-compatible object storage), with thumbnails generated at upload time and private objects served through the app's own proxy.
- **Mail:** one internal interface, three drivers — log, Resend, or Cloudflare Email Service — selected by environment variable. No SMTP anywhere.

## How deploys work

The binary is cross-built on a development machine, then shipped over SSH following the runbooks in the repo's `prompts/` directory: database backup first, stop, swap binary (keeping the previous one for rollback), sync static assets, start, verify health and hashed-asset URLs. Migrations ride inside the binary, so there is no migration folder to copy and forget.

## Why so boring?

Because boring scales down gracefully. One box means one place to look when something is wrong, one firewall to reason about, and a monthly bill you can count on one hand. This blog is itself just Markdown files in the repo, rendered by the same binary at `/blog` — infrastructure you can read is infrastructure you can audit.
