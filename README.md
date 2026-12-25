<p align="center">
  <img src="web/public/slugpost-icon-new-48.png" alt="SlugPost logo">
</p>

# SlugPost

**Instant publishing: write or paste, get a link.** No account needed — claim the post later.
A Rust port (`ntex` + SQLite + Sailfish) powering [slugpost.com](https://slugpost.com).

[![Rust](https://img.shields.io/badge/rust-1.97-orange?logo=rust)](https://www.rust-lang.org)
[![SQLite](https://img.shields.io/badge/SQLite-WAL-003B57?logo=sqlite)](https://www.sqlite.org/wal.html)
[![License: GPL-2.0](https://img.shields.io/badge/license-GPL--2.0-blue)](LICENSE)

**Live site:** [slugpost.com](https://slugpost.com) ·
**API documentation:** [slugpost.com/docs](https://slugpost.com/docs)

## Features

- **Publish in seconds** — anonymous posting with shareable slug URLs and no signup wall. Claim any post into your account later via its secure edit link.
- **Three editors** — Markdown (CodeMirror with live preview), raw HTML (dark IDE with device-width previews and autosave), and a **Visual Builder** (click-to-select, in-place text editing, image/link/typography panels, undo, device preview).
- **Build with your AI agent** — the `/publish` page offers a copy-prompt for coding agents (OpenCode, Claude Code, and others): the bundled `slugpost-landing` skill designs a page from a real reference, screenshot-checks its own work, and publishes it to SlugPost after your approval. The skill catalog is served at [`/public/skills/`](https://slugpost.com/public/skills/index.json); sign-in uses one-click device authorization, so no API key ever passes through chat.
- **AI assistance** — rewrite inside the publish page and both code editors (streaming, live-apply, selection or whole document), plus Visual Builder generation with automatic rights-cleared photos. Everything runs through your own OpenAI-compatible or Anthropic provider keys, proxied server-side — browsers never hold keys.
- **REST API v1** — named personal tokens (`Bearer slugpost_*`) for create/list/update/delete, device-flow login for agents and CLIs, multipart publishing for curl-only clients, and a separate moderation API (service token; 503 when unconfigured). See the [API documentation](https://slugpost.com/docs).
- **Custom domains** — pending → verify → promote flow, with per-domain homepages and post scoping.
- **Media library** — S3-compatible uploads (Wasabi) with per-user quotas, thumbnails, private objects served through the `/media/*` proxy, and presigned uploads.
- **Moderation** — posts go live instantly; a binary-spam filter plus an in-process AI reviewer (with second/third-model tiebreakers) quarantines abuse afterwards.
- **SEO built in** — domain-aware `/sitemap.xml`, `/rss.xml`, and `/robots.txt`.
- **Auth** — Google OAuth as the primary UI, plus an email/password backend (register/login, remember-me for 90 days, forgot/reset with 1-hour single-use tokens, optional email verification).
- **Operations** — one binary + one SQLite file; embedded migrations; async mail queue (`log` | `resend` | `cloudflare`); rate-limited auth routes; CSRF in production; CSP/security headers; graceful shutdown; `just backup` snapshots.

## Quick Start

### Prerequisites

- Rust 1.97+ via [rustup](https://rustup.rs)
- [`just`](https://github.com/casey/just) (`cargo install just` or `brew install just`)

The Tailwind and esbuild binaries auto-download into `.tools/` on first use — no other setup required.

```sh
cp .env.example .env
just dev   # → http://localhost:8081 (cargo watch auto-reload)
```

### Development commands

```sh
just dev-bg      # detached server (agent use); see just dev-status / dev-logs / dev-stop
just dev-restart # restart after .env changes
just dev-reset   # wipe local data, fresh DB
just smoke       # live smoke test against the running server
just css         # rebuild web/static/app.css from web/assets/input.css
just js          # rebundle editors + page scripts into web/static/
cargo test --workspace                                      # must stay green
cargo clippy --workspace --all-targets --tests -- -D warnings   # must stay clean
```

Never run `just dev` and `just dev-bg` at the same time — the manager refuses (check `just dev-status`). The server auto-rebuilds on `.rs`/`.stpl`/asset edits; only `.env` changes need a manual restart. Tests use temp-file databases (`:memory:` is banned — each pool connection would be a different DB). New queries follow the repository's pattern: one typed function per query in `src/db/<domain>.rs`, raw SQL, tests colocated.

## Configuration

Configuration is via environment variables (see [`.env.example`](.env.example) for the annotated reference; the same names work in the original Go app, so `.env` files are interchangeable):

| Variable | Default | Notes |
|---|---|---|
| `PORT` | `8081` | Listen port |
| `DB_PATH` | `./data/app.db` | SQLite file (WAL) |
| `BASE_URL` | `http://localhost:8081` | Used in email links; prod refuses to boot with a localhost value |
| `APP_ENV` | `dev` | `prod` enables CSRF + Secure cookies |
| `EMAIL_DRIVER` | `log` | `log` \| `resend` \| `cloudflare` (no SMTP; Gmail-only installs can use `log` in prod) |
| `REQUIRE_EMAIL_VERIFICATION` | `true` | `false` = register logs straight in |
| `ACCESS_LOG` | `true` | `true` \| `false` \| `errors` |
| `LOG_LEVEL` | `info` | `RUST_LOG` overrides when set |
| `TRUST_PROXY` | `false` | `true` behind Cloudflare/Caddy — otherwise all users share the proxy's rate-limit bucket |
| `FROM_EMAIL` | `noreply@example.com` | Sender address |
| `RESEND_API_KEY` | — | `re_...` |
| `CF_API_TOKEN` / `CF_ACCOUNT_ID` | — | Cloudflare Email Service |
| `GOOGLE_CLIENT_ID` / `GOOGLE_CLIENT_SECRET` | — | Google OAuth (both or none; unset hides the button) |
| `WASABI_*` | — | Media storage: `ACCESS_KEY` / `SECRET_KEY` / `BUCKET` / `REGION` / `ENDPOINT` (region defaults to `ap-southeast-1`) |
| `ASSET_MAX_COUNT_PER_USER` / `ASSET_MAX_BYTES_PER_USER` | `250` / `150 MiB` | Per-user media quota including thumbnails (post-process sizes); `0` = unlimited |
| `ASSET_UPLOAD_RATE_PER_MINUTE` | `10` | Per-user upload starts/min; `0` = unlimited |
| `SLOW_QUERY_MS` | `0` | Log DB queries slower than this (ms); 0 = off |
| `DB_POOL_SIZE` | `0` | ntex workers = SQLite read connections (1 per worker); 0 = auto (one per CPU) |
| `ENABLE_JSON_API` | `false` | Return JSON on list pages when `Accept: application/json` |
| `CNAME_TARGET` | `cname.slugpost.com` | Custom-domain CNAME target shown to users |
| `MODERATION_API_TOKEN` | — | Enables the moderation API |
| `MODERATE_ENABLE` | `false` | Master switch for the AI review worker |
| `OPENROUTER_API` | — | Server-side reviewer key (`OPENROUTER_API_KEY` also accepted) |
| `OPENROUTER_MODEL` | `respan/span-02` | Reviewer decision model |
| `OPENCODE_API` | — | Server-side second/third-brain key |
| `OPENCODE_MODEL` | `muse-ember-1.1` | Second-brain model (tiebreaker) |
| `OPENCODE_THIRD_MODEL` | `deepseek-v4.1-flash` | Third-brain model (double-unsure only) |

## Project Layout

```
src/main.rs        # entry: config → migrate → purge → ntex HttpServer (120s keep-alive reap) + graceful shutdown
src/moderate.rs    # AI review worker: quarantine abuse after publish
src/config.rs      # env config + boot validation table
src/db.rs          # open + migrate + query()/write() helpers (per-worker readers, single-writer group commit); REGISTERED drift check
src/db/<domain>.rs # one typed function per query, raw SQL, tests colocated
src/handler/       # one file per domain: posts, domains, media, seo, api, device, ai, setting, pages, auth, admin, errors (+ testsupport)
src/middleware/    # flash, session, csrf, security, ratelimit, requestid, recover, domain gate
src/auth|cookies|mail|validate|assets|templates|s3|jobs|audit|markdown|invariants
migrations/        # 0000N_name.sql, one table per file, embedded in the binary
blog/              # markdown posts served at /blog (one .md per post)
web/assets/        # sources: input.css, app.js, theme.js, page scripts, editor-*.ts (bundled)
web/static/        # build outputs (committed): app.css, app.js, theme.js, edit.js, html_editor.js, visual_builder.js
web/public/        # hand-placed files served as-is via /public (og-image, thumbnails, skills catalog)
web/templates/     # sailfish *.stpl: pages + _list partials
tools/dev          # dev lifecycle manager (background/status/logs/stop/reset/css/js)
tools/backup       # `just backup`: VACUUM INTO snapshot + gzip + prune
tools/new          # app scaffolder (install time only)
```

## Deployment

Systemd on a bare VPS is the primary target (Docker is secondary). Fill in the placeholders in the relevant prompt file and paste it to any coding agent — it deploys over SSH:

| Target | First deploy | Routine update |
|---|---|---|
| Bare VPS (systemd, primary) | `prompts/deploy-systemd.txt` | `prompts/update-systemd.txt` |
| Single container (secondary) | `prompts/deploy-docker.txt` | `prompts/update-docker.txt` |
| HTTPS afterwards | Cloudflare or Caddy in front | — |

First deploy writes a gitignored `deploy.env` (SSH address, paths, port); routine updates read it back. Migrations are embedded — nothing to copy. The static directory ships with the build (hashed assets + manifest in release).

### Before you go live

- [ ] `EMAIL_DRIVER` is `resend`/`cloudflare` if outbound mail is needed (Gmail-only: `log` is fine)
- [ ] `BASE_URL` is your `https://` domain
- [ ] Litestream replication + monitor set up (deploy prompt); no scheduled local DB dumps by design
- [ ] HTTPS in front (required for Secure cookies + CSRF)
- [ ] `TRUST_PROXY=true` behind that proxy (origin reachable only via the proxy)
- [ ] `cargo test` + clippy green on the commit you deploy

## Security

See [SECURITY.md](SECURITY.md) for the reporting policy.

## License

SlugPost is GPL-2.0 (see [LICENSE](LICENSE)). Third-party components keep their own licenses:

- **Visual Builder** — vendored from the Pursae Web Builder ([pursae/pursae](https://github.com/pursae/pursae), GPL-2.0-or-later; used here under GPL-2.0) with SlugPost adaptations. Provenance, license notes, and the modification patch: [`web/assets/vendor/builder/NOTICE`](web/assets/vendor/builder/NOTICE) and [`web/assets/vendor/builder-slugpost-copy.patch`](web/assets/vendor/builder-slugpost-copy.patch).
- **Agent skill references** — the build workflow in `web/public/skills/slugpost-landing/` is adapted from the MotionSites Web Builder skill (MIT, Copyright © 2026 MotionSites; see its bundled `LICENSE.txt`). The reference-design library it points to lives in the [maulanashalihin/claude-skill fork](https://github.com/maulanashalihin/claude-skill); example prompts and media remain © MotionSites.
