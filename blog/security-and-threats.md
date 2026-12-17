---
title: Constantly Attacked, Quietly Defended
date: 2026-12-17
category: Security
description: 2,725 failed SSH password attempts in a single week, round-the-clock port scans, and a binary-spam incident — what actually probes slugpost.com, and the layers that answer it.
---

Every public server on the internet lives under constant, low-grade attack. This is ours, measured from the logs for the week of December 10–17, 2026 — including the uncomfortable finding from an audit run the day this was published.

## What the logs show

### SSH brute force, around the clock

**2,725 failed SSH password attempts in seven days.** The loudest sources were `36.50.176.211` (350 attempts) and `94.184.44.130` (171). The usernames being tried — `admin`, `max`, `mysql`, `vpsuser`, `demo`, `sshadmin` — are textbook credential-stuffing wordlists, not anything tailored to SlugPost.

Zero of them succeeded. Every successful login in that window came from my own trusted IP over SSH keys, and the login history (`wtmp`) reaching back to August shows no successful foreign login at all.

### Network scans

Firewall logs show a steady background of probes: telnet (23), RDP (3389), direct-to-origin attempts on 80/443, and random high ports. All of it is dropped by the host firewall before reaching any service — most of it is scanners looking for anything that answers.

### Application abuse

December brought a different flavor: **38 binary-payload spam posts** — garbage bytes pasted as post bodies — along with **5 abusive accounts**, all purged and banned. Ordinary AI-generated and SEO spam also lands in the moderation queue daily.

## The layers

| Layer | What it stops |
|---|---|
| Cloudflare edge + origin firewall locked to Cloudflare's 22 published ranges | Direct-to-origin scans and floods |
| SSH keys only + fail2ban | Password brute force |
| Argon2id password hashing, HttpOnly sessions, CSRF in production, CSP/security headers, 20 req/min auth rate limit | Credential attacks, session theft, CSRF |
| Parameterized typed SQL + server-side validation + binary-spam heuristic filter | Injection and garbage payloads |
| Three-layer AI moderation after publish | Spam and abusive content |
| Litestream replication + pre-deploy snapshots + rollback binary | Data loss and bad deploys |

A few details worth stating plainly:

- **Posts go live instantly**, then moderation catches up. A deterministic filter rejects binary payloads at publish time (control-character and replacement-character heuristics), and an in-process reviewer — OpenRouter's Decisions model first, with two tiebreaker models behind it — quarantines abuse for a human queue.
- **Spoofing the origin firewall doesn't work.** The firewall only trusts Cloudflare's ranges, and an attacker on the public internet cannot complete a TCP handshake while pretending to be one of them.
- **Recovery is boring on purpose:** continuous off-box replication, a snapshot before every deploy, and the previous binary kept on disk. Rollback is a file copy.

## Honest gaps, found December 17

The audit behind this post found two real gaps, fixed the same day:

1. **Password authentication was still enabled on SSH**, and fail2ban was not installed. It is now key-only — the server no longer offers password login at all — with fail2ban banning an IP for an hour after 5 failures in 10 minutes. The top brute-force sources were banned within minutes of the jail starting, and failed-password logins have been zero since.
2. **HTTP traffic through Cloudflare still reaches the app, by design.** The firewall cannot distinguish a good reader from a bad one once Cloudflare forwards both; that layer is carried by Cloudflare's edge protections plus the app's own rate limits and validation.

One more non-gap: the VM also hosts a few of my other side projects, so several service ports are open by necessity. Each one is audited individually, but a shared box is always more surface than a dedicated one. That trade-off is the price of the one-small-VM setup described in [One Small VM Runs All of SlugPost](/blog/infrastructure).

The defense here is not exotic: a locked-down edge, key-only SSH, layered app checks, measured logs, and backups that are tested by being boring. We will update these numbers as they change.
