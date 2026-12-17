# Publishing to SlugPost — contract for agents

The page built by this skill is one self-contained HTML file. Publishing uses the
same create path as the `/publish` page's HTML tab, via the REST API v1
(`format: "html"`). The post is served byte-identical at its public URL — no
SlugPost chrome, no CSP — so the file must be a complete HTML document on its own
(see the build constraints in `SKILL.md` step 4).

`scripts/publish.py` (python3) and `scripts/publish.mjs` (node ≥18, global `fetch`) implement the
identical CLI — every flag and flow in this document applies to both; pick whichever runtime
exists on the machine. Both are zero-dependency single files.

## Credential resolution

Saved-key resolution in `scripts/publish.py` (validate anytime with
`--check-key`; output is masked like `slugpost_ab…wxyz`):

1. Environment variable `SLUGPOST_API_KEY` (format `slugpost_<48 hex chars>`).
2. File `~/.config/slugpost/credentials.json`: `{"api_key": "slugpost_…"}` (mode `0600`).

How the key gets there — teach it in this order:

1. **Device login (preferred).** `publish.py --login --no-wait` starts an
   RFC 8628 flow and prints a `verification_url` + short `user_code`. The
   user opens it (signing in if needed), confirms the code matches, and
   clicks Approve or Deny. `--login-finish` polls, receives the minted
   key once, and writes the credentials file itself. The key never passes
   through chat or the user's clipboard. Running plain `--login` does
   start+poll in one go (good in a human's own terminal). If no key is
   saved at publish/check time, the script auto-starts this flow
   (no-wait) and prints these instructions instead of failing blind.
2. **Manual save by the user (outside chat).** Sign in at
   <https://slugpost.com> (Google), open
   <https://slugpost.com/setting/api-key> → **Generate API key**, copy the
   key, then write `~/.config/slugpost/credentials.json` containing
   `{"api_key": "slugpost_…"}` — or export `SLUGPOST_API_KEY` into the
   environment *this agent process* inherits (OpenCode background service:
   `opencode service set env SLUGPOST_API_KEY …` + restart; another
   shell's export does not reach it — the file avoids all of this).
3. **Paste into chat — last resort only.** Accept, immediately write it to
   the credentials file (mode `0600`) without repeating it back, and warn
   the user the key now lives in this session's transcript, so they should
   regenerate it at `/setting/api-key` after publishing. Never solicit
   this unprompted, and never before the publish step.

The key is shown **once** at manual generation. Treat it like a password:
it can publish, edit, and delete every post on the account. Named tokens
can be listed and revoked per device in Settings → API Key. Never echo a
key back (masked form only), never commit it or the state file.

## API used by `scripts/publish.py`

Base URL defaults to `https://slugpost.com` (override: `--base-url` or env
`SLUGPOST_BASE_URL`). All calls send `Authorization: Bearer <key>`.

| Call | Purpose |
|---|---|
| `POST /api/v1/posts` | Create. Body: `{content, format:"html", title, slug?, description?, status?, visibility?, domain?}` → `201 {post:{slug, public_url, edit_url, edit_token, …}}` |
| `GET /api/v1/posts/{slug}` (`?domain=` optional) | Does this slug exist **and belong to the key's user**? (404 also when owned by someone else — no existence leak) |
| `PUT /api/v1/posts/{slug}` (`?domain=` optional) | Update in place. Body must include `content` (JSON field or multipart file field); `format`/`status`/`visibility` optional (`visibility` public/unlisted flips an inspectable preview to final in place, same slug). Title is re-extracted from the first `<h1>`, so keep the H1 stable across edits. |
| `DELETE /api/v1/posts/{slug}` | Delete (only when the user explicitly asks) |
| `POST /api/v1/device/start` | Start device login. Body `{client_name?}` → `{device_code, user_code, verification_url, expires_in:600, interval:5}` (rate-limited) |
| `POST /api/v1/device/token` | Poll device login. Body `{device_code}` → `428 authorization_pending` / `429 slow_down` / `400 access_denied|expired_token`, or once: `{success:true, access_token, api_key}` |

Create semantics worth knowing:

- `slug` omitted → auto-generated from `title` (suffixed on collision). Explicit
  slugs must be ≥2 chars of lowercase letters, digits, hyphens. Uniqueness is
  per-domain; `domain` omitted/`""` = main app, a custom domain must be verified
  and owned by the account.
- `title` omitted → extracted from `<title>`/first `<h1>`, else the slug.
- `description` is truncated to 500 chars server-side.
- `status: "draft"` posts are invisible at their public URL (owner preview via
  the edit link's editor). Default is `published` (live instantly; a moderation
  reviewer may quarantine spam afterwards — legitimate marketing pages pass).
- Response `public_url` is absolute for custom domains and `${BASE_URL}/slug`
  shape on the main app; `edit_url` is relative (`/{slug}/edit/{token}`) — prefix
  it with the base URL before giving it to the user.

Update semantics: `PUT` does **not** accept `title`/`description`/`visibility`
today — it re-derives the title from content and keeps the stored description.
If the user wants a new meta description, that is a settings-page edit for now.
The state file (below) is what keeps updates pointed at the right slug.

## State file `.slugpost-landing.json`

`publish.py` writes `{slug, domain, public_url, edit_url, post_id, updated_at}`
next to where it runs (override with `--state`). It contains the edit token, so:
mode `0600`, and the skill must keep it out of git (mention this to the user).
On the next publish it reuses the stored slug: `GET` first — if the post still
exists and is owned, `PUT` updates it; if `GET` 404s (deleted, or key changed),
it falls back to creating a fresh post.

**Preview → final lifecycle (the instance is the preview server).** Publish with `visibility: unlisted` for a shareable preview at the final slug — live at its URL, excluded from indexes/sitemap/RSS, anyone with the link can open it. Flip with PUT `visibility: public` when the user approves: same slug, same URL throughout. Later content updates are PUTs of the new file (script or multipart curl); no local preview server is involved at any point. Drafts (`status: draft`) are invisible at the public URL — preview those only via the edit link.

## No-runtime fallback (curl only)

When neither python3 nor node/bun exists, the whole flow works with curl
(built into macOS, Linux, and Windows 10+ as curl.exe; same commands in
PowerShell). Keep secrets in files/variables only — never echo them:

```bash
BASE=https://slugpost.com
H='Content-Type: application/json'

# 1) Device login: start, relay verification_url + user_code to the user, wait.
curl -s -X POST $BASE/api/v1/device/start -H "$H" \
  -d '{"client_name":"SlugPost skill (curl)"}' -o /tmp/device-start.json
DC=$(grep -oE '"device_code":"[^"]+"' /tmp/device-start.json | cut -d'"' -f4)

# 2) Poll every ~5s until 200 (428 = pending, 429 = slow_down, keep waiting):
curl -s -X POST $BASE/api/v1/device/token -H "$H" \
  -d "{\"device_code\":\"$DC\"}" -o /tmp/device-token.json

# 3) Save the key without printing it, then load it into a variable:
mkdir -p ~/.config/slugpost && chmod 700 ~/.config/slugpost
printf '{"api_key": "%s"}\n' "$(grep -oE 'slugpost_[0-9a-f]+' /tmp/device-token.json | head -1)" \
  > ~/.config/slugpost/credentials.json && chmod 600 ~/.config/slugpost/credentials.json
KEY=$(grep -oE 'slugpost_[0-9a-f]+' ~/.config/slugpost/credentials.json)

# 4) Validate: 200 = valid (prints your post count), 401 = regenerate at $BASE/setting/api-key
curl -s $BASE/api/v1/posts -H "Authorization: Bearer $KEY"

# 5) Publish the unlisted preview, then flip it public after approval (same slug):
curl -s -X POST $BASE/api/v1/posts -H "Authorization: Bearer $KEY" \
  -F content=@landing/index.html -F format=html -F visibility=unlisted -F title="..."
curl -s -X PUT $BASE/api/v1/posts/<slug> -H "Authorization: Bearer $KEY" \
  -F content=@landing/index.html -F visibility=public
```

Record `slug`, `public_url`, and `edit_url` from the publish response into
`.slugpost-landing.json` (same fields the scripts write; keep it gitignored).
On Windows PowerShell, `curl.exe` accepts the same flags; for the small JSON
bodies you can also use `Invoke-RestMethod`. If even curl is unavailable, the
last resort is human-in-the-loop: the user drags `landing/index.html` onto
the `/publish` page (HTML format) themselves — no key or install involved.

## Errors you will actually see

| Status | Meaning | Do this |
|---|---|---|
| `401` | Key missing/wrong/revoked (regenerated in settings) | Stop. Explain where to generate a new key; do not guess or retry blindly. |
| `409` | Slug already taken (on create, or in destination domain on move) | Pick a new slug (the script suffixes auto-derived slugs; for an explicit slug, tell the user and ask). |
| `400 invalid format…` | `format` not `html`/`markdown`/`builder`, or binary-looking content | Send the file as-is with `format:"html"`; never send base64/binary payloads as content. |
| `400 content is required` | Empty body | Check the file path — you published an empty/missing file. |
| `403/404 domain…` | Custom domain not verified or not owned | Publish to the main app (omit `domain`), or point the user to Settings → Domains. |
| `404 post not found` (on update) | Not your post, wrong `?domain=`, or quarantined | Do not try to take over someone else's slug. Create a new post or fix the domain. |
| Network error | Base URL unreachable (or a self-hosted instance that is down) | Report it plainly; offer `--base-url` for self-hosted instances. |

## After publishing

Always verify the **live** URL, not just the local file:
`python scripts/shoot.py <public_url> shots-live/` and look at the shots.
Note the first-paint frame: external media/fonts load live, so a failure that
was impossible locally (hotlink blocked, wrong CDN path) shows up here — fix
the file and re-publish (update), then re-shoot.
