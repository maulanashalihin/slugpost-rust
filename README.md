<p align="center">
  <img src="web/public/slugpost-icon-new-48.png" alt="SlugPost logo">
</p>

# SlugPost (Rust)

Instant publishing: write or paste, get a link. No account needed —
claim the post later. Rust port (`axum` + SQLite + Sailfish) powering
[slugpost.com](https://slugpost.com).

[![Rust](https://img.shields.io/badge/rust-1.85-orange?logo=rust)](https://www.rust-lang.org)
[![SQLite](https://img.shields.io/badge/SQLite-WAL-003B57?logo=sqlite)](https://www.sqlite.org/wal.html)
[![License: GPL-2.0](https://img.shields.io/badge/license-GPL--2.0-blue)](LICENSE)

## what you get

- **Publish in seconds** — anonymous posting, shareable slug URLs, no signup wall. Claim a post into your account later via secure edit link.
- **Three editors** — Markdown (CodeMirror, live preview), raw HTML (dark IDE, device widths, autosave), and a **Visual Builder** (click-to-select, in-place text edit, image/link/typography panels, undo, device preview).
- **AI** — rewrite in publish and both code editors (streaming SSE, live-apply, selection or whole document) plus Visual Builder generation with automatic rights-cleared photos, all through your own OpenAI-compatible/Anthropic provider keys (server-side proxy — browsers never hold keys).
- **Moderation** — posts go live instantly; a binary-spam filter plus an in-process AI reviewer quarantines abuse afterwards.
- **Custom domains** — pending → verify → promote flow, per-domain homepages and post scoping.
- **Media library** — S3-compatible uploads (Wasabi), thumbnails, private objects served via `/media/*` proxy, presigned uploads.
- **SEO built in** — `/sitemap.xml`, `/rss.xml`, `/robots.txt`, all domain-aware.
- **REST API v1** (`Bearer slugpost_*`) + moderation API (service token, 503 when unconfigured).
- **Auth** — Google OAuth (primary UI) + email/password backend (register/login, remember-me 90d, forgot/reset with 1h single-use tokens, email verification toggle).
- **Ops** — one binary + one SQLite file, embedded migrations, async mail queue (`log|resend|cloudflare`), rate-limited auth routes, CSRF (prod), CSP/security headers, graceful shutdown, `just backup` snapshots.

## quickstart

```sh
cp .env.example .env
just dev   # → http://localhost:8081 (cargo watch auto-reload)
```

One-time installs: Rust 1.85+ via [rustup](https://rustup.rs), `just`
(`cargo install just` / `brew install just`). The tailwind + esbuild
binaries auto-download into `.tools/` on first use — no manual setup.

```sh
just dev-bg      # detached (agent use); just dev-status / just dev-logs / just dev-stop
just dev-restart # restart after .env changes
just dev-reset   # wipe local data, fresh DB
just smoke       # live smoke test against the running server
just css         # rebuild web/static/app.css from web/assets/input.css
just js          # rebundle editors + page scripts into web/static/
cargo test --workspace                                   # must stay green
cargo clippy --workspace --all-targets --tests -- -D warnings   # must stay clean
```

Never run `just dev` and `just dev-bg` at the same time (the manager
refuses — check `just dev-status`). Server auto-rebuilds on `.rs`/`.stpl`/
asset edits; only `.env` changes need a manual restart. Tests use
temp-file DBs (`:memory:` is banned — each pool connection would be a
different DB). New queries follow the dulak pattern: one typed function
per query in `src/db/<domain>.rs`, raw SQL, test colocated.

## configuration

Same names as the Go app (`.env` files are interchangeable):

| var | default | notes |
|---|---|---|
| `PORT` | `8081` | listen port |
| `DB_PATH` | `./data/app.db` | SQLite file (WAL) |
| `BASE_URL` | `http://localhost:8081` | used in email links |
| `APP_ENV` | `dev` | `prod` enables CSRF + Secure cookies |
| `EMAIL_DRIVER` | `log` | `log` \| `resend` \| `cloudflare` (no SMTP: Gmail-only) |
| `REQUIRE_EMAIL_VERIFICATION` | `true` | `false` = register logs straight in |
| `ACCESS_LOG` | `true` | `true` \| `false` \| `errors` |
| `LOG_LEVEL` | `info` | `RUST_LOG` overrides when set |
| `TRUST_PROXY` | `false` | `true` behind Cloudflare/Caddy (else all users share one rate-limit bucket) |
| `FROM_EMAIL` | `noreply@example.com` | sender address |
| `RESEND_API_KEY` | — | `re_...` |
| `CF_API_TOKEN` / `CF_ACCOUNT_ID` | — | Cloudflare Email Service |
| `GOOGLE_CLIENT_ID` / `GOOGLE_CLIENT_SECRET` | — | Google OAuth (both or none; unset = button hidden) |
| `WASABI_*` | — | media storage: `ACCESS_KEY`/`SECRET_KEY`/`BUCKET`/`REGION`/`ENDPOINT` (region defaults `ap-southeast-1`) |
| `ASSET_MAX_COUNT_PER_USER` / `ASSET_MAX_BYTES_PER_USER` | `250` / `150 MiB` | per-user media quota incl. thumbnails (post-process sizes); `0` = unlimited |
| `ASSET_UPLOAD_RATE_PER_MINUTE` | `10` | per-user upload starts/min; `0` = unlimited |
| `SLOW_QUERY_MS` | `0` | log DB queries slower than this (ms); 0 = off |
| `DB_POOL_SIZE` | `0` | SQLite read pool; 0 = auto (one connection per CPU) |
| `ENABLE_JSON_API` | `false` | JSON on list pages when `Accept: application/json` |
| `CNAME_TARGET` | `cname.slugpost.com` | custom-domain CNAME target shown to users |
| `MODERATION_API_TOKEN` | — | enables the moderation API |
| `MODERATE_ENABLE` | `false` | master switch for the AI review worker |
| `OPENROUTER_API` | — | server-side reviewer key (`OPENROUTER_API_KEY` also accepted) |
| `OPENROUTER_MODEL` | `respan/span-02` | reviewer decision model |
| `OPENCODE_API` | — | server-side second/third-brain key |
| `OPENCODE_MODEL` | `muse-ember-1.1` | second-brain model (tiebreaker) |
| `OPENCODE_THIRD_MODEL` | `deepseek-v4.1-flash` | third-brain model (double-unsure only) |

Prod refuses to boot with a localhost `BASE_URL`. `EMAIL_DRIVER=log` is
allowed in prod (Gmail-only: no outbound mail exists).

## layout

```
src/main.rs        # entry: config → migrate → purge → serve + graceful shutdown
src/serve.rs       # accept loop + idle reap deadline (mirrors axum::serve) + graceful drain
src/moderate.rs    # AI review worker: quarantine abuse after publish
src/config.rs      # env config + boot validation table
src/db.rs          # open + migrate + blocking() helper; REGISTERED drift check
src/db/<domain>.rs # dulak: ONE typed fn per query + test in the same file
src/handler/       # one file per domain: posts, domains, media, seo, api, ai, setting, pages, auth, admin, errors (+ testsupport)
src/middleware/    # flash, session, csrf, security, ratelimit, requestid, recover, domain gate
src/auth|cookies|mail|validate|assets|templates|s3|jobs|audit|markdown|invariants
migrations/        # 0000N_name.sql, one table per file, embedded in the binary
blog/              # markdown posts served at /blog (one .md per post)
web/assets/        # sources: input.css, app.js, theme.js, page scripts, editor-*.ts (bundled)
web/static/        # build outputs (committed): app.css, app.js, theme.js, edit.js, html_editor.js, visual_builder.js
web/public/        # hand-placed images served as-is via /public (og-image, thumbnails)
web/templates/     # sailfish *.stpl: pages + _list partials
tools/dev          # dev lifecycle manager (background/status/logs/stop/reset/css/js)
tools/backup       # `just backup`: VACUUM INTO snapshot + gzip + prune
tools/new          # app scaffolder (install time only)
```

## credits

SlugPost itself is GPL-2.0 (see [LICENSE](LICENSE)). Third-party components keep their own licenses:

- **Visual Builder** — vendored from the Pursae Web Builder ([pursae/pursae](https://github.com/pursae/pursae), GPL-2.0-or-later; used here under GPL-2.0) with SlugPost adaptations. Provenance, license notes, and the modification patch: [`web/assets/vendor/builder/NOTICE`](web/assets/vendor/builder/NOTICE) and [`web/assets/vendor/builder-slugpost-copy.patch`](web/assets/vendor/builder-slugpost-copy.patch).

## deploy

Systemd on a bare VPS (Docker secondary). Fill the placeholders in the
prompt file, paste it to any coding agent — it deploys over SSH:

| target | first deploy | routine update |
|---|---|---|
| bare VPS (systemd, primary) | `prompts/deploy-systemd.txt` | `prompts/update-systemd.txt` |
| single container (secondary) | `prompts/deploy-docker.txt` | `prompts/update-docker.txt` |
| HTTPS afterwards | Cloudflare or Caddy in front | — |

First deploy writes gitignored `deploy.env` (SSH address, paths, port);
updates read it back. Migrations are embedded — nothing to copy. Static
dir ships with the build (hashed assets + manifest in release).

### Before you go live

- [ ] `EMAIL_DRIVER` is `resend`/`cloudflare` if outbound mail is needed (Gmail-only: `log` is fine)
- [ ] `BASE_URL` is your `https://` domain
- [ ] Litestream replication + monitor set up (deploy prompt); no scheduled local DB dumps by design
- [ ] HTTPS in front (required for Secure cookies + CSRF)
- [ ] `TRUST_PROXY=true` behind that proxy (origin reachable only via the proxy)
- [ ] `cargo test` + clippy green on the commit you deploy
