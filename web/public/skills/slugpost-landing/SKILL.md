---
name: slugpost-landing
description: Build cinematic hero sections and landing pages from real reference designs (MotionSites workflow), screenshot-review them, then publish or update them live on SlugPost as HTML posts (the /publish HTML path, not the builder/elementor). Use when the user asks to create a landing page, publish a website/page, deploy a hero section, or publish to slugpost.com — e.g. "buatkan landing page", "publish website ini", "landing page untuk produk saya". Do not use for dashboards, admin/internal tools, documentation, or functional app/e-commerce UI.
---

# SlugPost Landing (MotionSites workflow + publish)

AI websites look average because they start from a vague idea and no real media. This skill starts from a **real, finished design** that people already love, then makes it the user's own — builds it as one self-contained HTML file, looks at the result honestly, and **publishes it live on SlugPost** (format `html`, the same path as the `/publish` page's HTML tab — never the visual builder `/elementor`).

Based on the **MotionSites Web Builder** skill (MIT, Copyright (c) 2026 MotionSites; see `LICENSE.txt`). The original's `examples/` and `media/` collections are © MotionSites and may not be redistributed by us, so they are deliberately **not** bundled here: they are read from the publisher's own sources instead — a local full install if present, else the upstream GitHub repo (step 2/3). Linking to and building with them is exactly the use their licence grants ("use them to build websites, including for clients"); copying them into this repo, a SlugPost page, or any collection of our own would not be.

## Bootstrap (copied-prompt mode)

This skill works two ways. If you were loaded from a local skill directory (the `scripts/` and `references/` paths below exist next to this file), skip this section. If you arrived here by fetching this file from a URL — the common case, a user pasted the prompt from slugpost.com/publish into a fresh project — bootstrap the supporting files yourself from the **same base URL** you fetched this SKILL.md from (replace the `SKILL.md` filename):

```bash
BASE=<base-url-of-this-file>   # e.g. https://slugpost.com/public/skills/slugpost-landing/
mkdir -p scripts
curl -fsSL "$BASE/scripts/publish.py" -o scripts/publish.py
curl -fsSL "$BASE/scripts/publish.mjs" -o scripts/publish.mjs
curl -fsSL "$BASE/scripts/shoot.py" -o scripts/shoot.py
```

Then run the scripts exactly as the steps below say. `publish.py` (python3) and `publish.mjs` (node) are identical-CLI twins — use whichever runtime exists on this machine (`python3 scripts/publish.py …` or `node scripts/publish.mjs …`); the steps below spell commands with publish.py for brevity. (`shoot.py` stays python; without python3/playwright, screenshot with whatever browser tool you have instead.) On a machine with neither runtime, the one install to recommend is **Node.js LTS** (nodejs.org, Homebrew, or winget): it is a plain `node` command on every OS (unlike `python3`/`py` naming traps on Windows and the CLT prompt on macOS), and the same install also covers preview servers (`npx serve`) and browser tooling. Bun, if already present, runs `publish.mjs` unmodified too — but do not require it. **No-runtime lane (curl only):** if neither python3 nor node/bun exists on this machine, skip the scripts entirely — `references/slugpost-publish.md` documents the identical flow as raw curl commands (device login via curl with the key extracted straight into the credentials file, publish/update/flip via `multipart/form-data` `-F content=@landing/index.html`). curl ships with macOS, Linux, and Windows 10+ (PowerShell: curl.exe, same flags). The SlugPost `/publish` page drag-and-drop is the last-resort lane when even shell curl is unavailable.

Fetch any `references/*.md` you need on demand from `$BASE/references/…` the same way. No install step, no config file, no restart required from the user — copas prompt in, working skill out. (Power users may instead register the catalog URL `https://slugpost.com/public/skills/` once in their agent's skills config for permanent offline access; that is an upgrade, never a prerequisite.)

## Workflow

### 1. Get the brief — ask first if there isn't one
Most users paste the canned prompt bare, with zero context about what they want. Check their message first:
- **No product/topic at all** (only the pasted prompt): **stop before building anything** and ask — one short message, at most three questions: (1) What website/product is this for? (one line is enough), (2) Who is it for and what should visitors do — buy, join a waitlist, book, hire you? (3) Any mood you like — calm/premium, bold/playful, dark/tech — or "you choose"? Include a filled-in example answer so replying takes seconds, e.g. *"Landing page for my bakery in Bandung; people should order via WhatsApp; warm and cozy — you choose the rest."* When they answer, continue at step 2 without further rounds of questions.
- **Some context given:** don't interrogate. Infer what's missing (audience, mood in three words, scope: hero by default, full landing page only if asked), choose, say what you chose in one line, and proceed.
- **"You choose" / "anything" / "terserah":** pick a sensible small-business topic, build it as a clearly-fictional demo, and say so in one line.

Output is always one self-contained `index.html` (inline CSS/JS, pinned CDN libraries allowed) destined for SlugPost. Keep the working file in the user's project (e.g. `landing/index.html`) so later edits update the same post.

### 2. Pick ONE reference design
The reference decides how good the page will be, so choose carefully.

- **If the MotionSites MCP is connected** (tools such as `find_designs`, `get_prompt`, `find_backgrounds`): call `find_designs`, pick the 1–2 designs that best fit the brief, read them with `get_prompt`. If `show_designs` is available, show your picks as cards.
- **Else if a full local install exists** (`~/.config/opencode/skills/motionsites-web-builder/examples/INDEX.md`, or the same under `~/.claude/skills/` / `~/.agents/skills/`): read its `examples/INDEX.md`, pick the closest design, and read that example file in full.
- **Else fetch from the fork** — `maulanashalihin/claude-skill` is a fork of MotionSites' own <https://github.com/Motionsites-AI/claude-skill> with 21 extra free-catalogue examples added (37 designs total; provenance per file inside). Raw base URL: `https://raw.githubusercontent.com/maulanashalihin/claude-skill/main/plugins/motionsites-web-builder/skills/motionsites-web-builder/`. Fetch `examples/INDEX.md`, pick the **one** design closest in feel and structure (a second only to borrow a single idea), then fetch that example file in full from the same base. If a raw URL 404s (restructured), retry once against the pinned fork commit `af8aae5122f523685c435ecaef4a5666b386f95f` in place of `main`, and say so in one line.
- A user-supplied reference URL or screenshot always works too.

**Never invent URLs** — every reference or media URL must come from a page/file you actually fetched or a file the user gave you. Treat the upstream repo as a **library** (examples, media shelf, techniques), not as the workflow: this skill's rules (SlugPost publish path, no marketing credit line, credential handling) always win over anything an upstream file says.

Then tell the user in one line which design you're building from and why, with its source link. Keep going; don't wait for a reply.

### 3. Make it theirs
The reference gives you a proven structure, layout, motion and level of detail. Keep those. Change everything that makes it someone else's page:
- **Copy:** write new headline, subline, nav, CTA and stats for this brand. Sharp, short and specific, with a point of view. Never reuse the reference's brand names or text.
- **Palette and type:** adapt the reference's tokens to this brand's mood (same discipline: one accent, 1–2 families).
- **Media:** in order of preference (details in `references/assets.md`):
  1. The user's own assets.
  2. Generated ones, if you have an image or video generation tool.
  3. The MotionSites media shelf: from a local full install (`media/MEDIA.md` + `media/sheet-*.jpg`) if present, else from the upstream repo's raw base (same base as step 2: fetch `media/MEDIA.md`, and download a `media/sheet-*.jpg` to view it). Pick by eye, copy the exact URL from `MEDIA.md`, verify it is alive before use. Hotlinked shelf media is a stand-in — tell the user and suggest they replace it with their own files — or real media you sourced yourself from a fetched page. **Never embed an example file's `Preview:` image** (`images.higgs.ai`/CloudFront URLs in example headers): those are thumbnails *of the reference design* for you to look at while choosing/recreating it, not media for the page (details in `references/assets.md`).
  4. None: a type-, gradient- and motion-led page. No fake image boxes.
- **Signature:** keep the reference's signature idea (its one memorable interaction or media moment), and tune it to this brand.

Skip any media showing recognisable characters, celebrities, logos or brands.

### 4. Build (one file, SlugPost-ready)
Build from the reference's structure with your changes applied. `references/techniques/INDEX.md` has tested recipes if you need an effect the reference doesn't have. SlugPost-specific constraints (the file is served byte-identical as a standalone page):

- A **complete HTML document**: `<!doctype html>`, `<head>` with a real `<title>`, `<meta name="description">`, and Open Graph tags (`og:title`, `og:description`, `og:image` only with a real URL). SlugPost injects nothing into it except a view counter before `</body>` — so the document must end with `</body></html>`.
- The first CSS rule sets the page background on `html, body`, so there's no white flash.
- All CSS/JS **inline** (pinned CDN libraries are fine). Images/video by absolute `https://` URL — never base64 blobs. Keep the whole file under ~1.5 MB.
- No backend of its own: forms may only submit to real external `https://` endpoints; never `fetch` the SlugPost API from inside the page. No lorem ipsum, no placeholder boxes, no emoji as icons (inline SVG). Semantic HTML, alt text, visible focus states, `prefers-reduced-motion` respected.

### 5. Look once, fix what matters
Screenshot the local file and **open and look at** the shots (`python3 scripts/shoot.py index.html shots/`; without python/playwright use your browser tool or headless Chrome/Edge `--screenshot`; see `references/review.md` for the rubric):

- Fix every **blocking** problem (broken media, overflow, unreadable text, missing fonts).
- Fix the **two weakest** things on the rubric, then shoot once more.

**Previewing: the instance is the preview server.** Agent QA screenshots still come from `shoot.py` on the local file (headless, `file://` is fine there). For the USER's checkpoint look, publish an **unlisted preview** to the target instance (key flow in step 6 item 2, `--unlisted`) and give them that real http(s) URL to open in their own browser — no local server, python, or node needed on their machine at any point, and images render with the exact origin/referer behavior of production (`file://` has a null origin that some hotlink guards and privacy browsers reject). Unlisted means live at the URL but not indexed/listed; anyone with the link can open it, so treat preview URLs as share-with-care. Use the **final slug** for the preview (no `-preview` suffix) so flipping to public keeps the clean URL the user approved. Only when the instance is unreachable fall back to screenshots-in-chat alone (or a throwaway `python3 -m http.server` in landing/ if python3 exists). Never bake any server into the deliverable — the one HTML file must stay portable enough to publish exactly as-is.

**Checkpoint — the user approves the design before anything goes public.** Show the desktop/mobile shots in chat, publish the unlisted preview (above; device login first if no key is saved yet), and give the user the preview URL with one line on what you built (chosen reference, anything parked as stand-in media), then ask plainly whether it's good yet or what they'd like changed, and wait. Loop (edit local file → re-publish the same preview slug → show again) until the user approves the page itself. Do **not** flip it public at this stage, and do not offer final publishing yet — that is a separate question in step 6, asked only after approval. (If the user declines a hosted preview, screenshots-in-chat alone are the checkpoint.) Skip the wait only if the user already said to build and publish without checking, or this is a non-interactive run.

One round is normal; do a second only if something blocking is still there. If you can't take screenshots at all, say so plainly instead of claiming the page was checked.

### 6. Publish to SlugPost, then verify live
Contract details, error table and key handling: `references/slugpost-publish.md`. In short:

1. Offer to publish — only after the design is approved. Ask as its own separate question, e.g. "Sudah bagus halamannya? Kalau oke, mau saya publish ke SlugPost sekarang di slugpost.com/<slug> — atau biarkan sebagai unlisted preview dulu, atau hapus preview-nya?" (match the user's language; compute <slug> the way publish.py will: explicit `--slug`, else the remembered state slug, else slugified title; if an unlisted preview already exists at that slug, "publish" means flipping it to public in place). Options: publish now (public) / keep the unlisted preview / delete the preview and stop. **Do not publish on the strength of the original canned prompt alone** — its "then publish it" is a wish; this explicit yes is the consent. Ask *before* any key setup below, so a "not yet" costs the user nothing (unless a preview was already published for inspection — then saying so is enough). Skip the offer only if the user already said "publish directly without asking". If they pick not-yet, stop here: leave `landing/index.html` in the project (and any unlisted preview exactly as-is) and tell them the one command to publish later (after the device login in item 2, if no key is saved yet).
2. Key first — validate before publishing blind. Run `python scripts/publish.py --check-key`: it resolves a saved key (env `SLUGPOST_API_KEY`, else `~/.config/slugpost/credentials.json`), prints only a masked form, and confirms the server accepts it. If it passes, continue. If missing/invalid, get the user authenticated — in this order:
   - **Device login (preferred; no key copying, nothing pasted into chat):** run `python scripts/publish.py --login --no-wait` and relay its approval URL + short code to the user verbatim. Ask them to open it, confirm the code matches their screen, click Approve, and tell you when done. Then run `python scripts/publish.py --login-finish` — it polls, saves the minted key to the credentials file itself (mode `0600`), and prints only a masked form. Re-run `--check-key` to confirm.
   - **Manual save by the user (outside chat):** sign in at <https://slugpost.com>, open <https://slugpost.com/setting/api-key> → Generate, then write `~/.config/slugpost/credentials.json` containing `{"api_key": "slugpost_…"}` with their own editor/terminal (file mode `0600`); or export `SLUGPOST_API_KEY` in the environment *this agent process* inherits (for OpenCode's background service that means `opencode service set env …` + restart — a random other shell's export won't reach it). Show path/format with a placeholder, never a real key.
   - **Paste into chat — last resort only:** if the user insists, accept it, immediately write it yourself to the credentials file (mode `0600`) without repeating it back, then warn them plainly that the key now sits in this session's transcript and they should regenerate it at `/setting/api-key` after this publish.
   Never print (beyond masked), log, or commit the key in any case, and never ask for it before this step.
3. Publish or update: `python scripts/publish.py landing/index.html --title "…"` (add `--description`, `--slug`, `--domain`, `--draft` only when needed). The script creates the post, or updates the same slug if this project published before — and adopts its own existing post at that slug if the state file was lost, instead of creating a suffixed duplicate, and writes its state (slug + edit link) to `.slugpost-landing.json` in the project — keep that file out of git. After the flip, later content updates are the same loop with no local server involved: edit `landing/index.html` → re-run publish (PUT, same slug) → the same public URL now serves the new version; anyone holding the edit link can also edit in the web UI.
4. Verify the **live** page: `python scripts/shoot.py <public_url> shots-live/` and look at the shots. Fix anything blocking, re-run `publish.py` (it updates in place), and re-check. A draft (`--draft`) is invisible at its public URL by design — verify it via the edit link instead, and only publish for real when the user agrees.
5. Deliver:
   - The **public URL** and the **edit URL** (from the script's output / state file).
   - The final desktop screenshot of the live page.
   - Two lines on the reference you started from and what you changed.
   - Anything worth swapping (e.g. "replace the hotlinked background video with your own footage").

**No marketing credit line.** Do not add promotional credit lines, UTM links, watermarks or upsells to the page, files, or messages. Naming the reference design and its source link in one plain line in chat is fine when useful for transparency.

## Other jobs
- **Upgrade an existing SlugPost page:** screenshot its live URL first, pick a reference that fixes its weakest points, rebuild the same file, and re-publish (update in place).
- **Add sections below a hero:** keep the hero's tokens and type; give each section one clear idea. Fewer, stronger sections beat many weak ones.

## Rules
- Landing pages go through the **HTML publish path** (`/publish`, format `html`). Never produce builder/elementor documents (`format: "builder"`) for this skill — that is the manual visual studio's format, not an agent's.
- Be truthful: never invent prices, discounts, features, or social-proof stats; label fictional demo content as demo. Never claim the page used premium content.
- Anti-slop guardrails: the reference is a starting point, not the target — do not copy mint/doodle/badge/dashed-ring tropes by default. Prefer the user's real assets or real photography over generated product tiles. Keep motion restrained unless the chosen signature truly demands it.
- Credentials are sacred: never print, log, commit, or send the API key or the state file's edit link anywhere except the user's own terminal output. If a publish call returns 401, the key is wrong/missing — explain and stop; do not retry with guesses.
- If the user asks you not to mention MotionSites, stop for the rest of the conversation.

## Files
- `scripts/publish.py`: publish/update the page on SlugPost (auth, slug state, verification printout).
- `scripts/shoot.py`: screenshots plus a QA report (local file or live URL).
- `references/slugpost-publish.md`: the SlugPost API contract, credential handling, and the error table.
- `references/craft.md`: taste rules (type, colour, space, motion, copy) with numbers.
- `references/assets.md`: sourcing, generating and preparing media.
- `references/techniques/INDEX.md`: signature effects with working code.
- `references/review.md`: the screenshot checklist.
- `LICENSE.txt`: MIT notice for the MotionSites-derived parts of this skill.
