#!/usr/bin/env node
// Publish (or update) a self-contained landing-page HTML file on SlugPost.
// Node.js twin of publish.py — identical CLI and behavior, zero dependencies
// (global fetch, Node >= 18). Use whichever runtime the machine has.
//
// Usage:
//   node scripts/publish.mjs landing/index.html --title "Acme — Widgets" \
//       [--description "…"] [--slug acme] [--domain blog.example.com] [--draft] [--unlisted]
//   node scripts/publish.mjs --check-key        # validate the saved API key (masked)
//   node scripts/publish.mjs --login            # device login: approve in browser, key saved for you
//   node scripts/publish.mjs --login --no-wait  # start login, print approval URL/code, exit
//   node scripts/publish.mjs --login-finish     # after approval: collect the key and save it
//
// Authentication (in order):
//   * $SLUGPOST_API_KEY, else ~/.config/slugpost/credentials.json
//     ({"api_key": "slugpost_…"}, mode 0600). The key is never printed in full.
//   * No saved key? Publishing/checking starts a device login instead.
//
// Base URL: --base-url, else $SLUGPOST_BASE_URL, else https://slugpost.com.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const MAX_BYTES = 1_900_000; // server caps request bodies at 3 MB; stay well under it.

const args = { title: "", description: "", slug: "", domain: "", baseUrl: "", state: ".slugpost-landing.json", visibility: "public", draft: false, unlisted: false, checkKey: false, login: false, noWait: false, loginFinish: false, file: "" };
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  const next = () => argv[++i] ?? "";
  if (a === "--title") args.title = next();
  else if (a === "--description") args.description = next();
  else if (a === "--slug") args.slug = next();
  else if (a === "--domain") args.domain = next();
  else if (a === "--base-url") args.baseUrl = next();
  else if (a === "--state") args.state = next();
  else if (a === "--visibility") args.visibility = next();
  else if (a === "--draft") args.draft = true;
  else if (a === "--unlisted") args.unlisted = true;
  else if (a === "--check-key") args.checkKey = true;
  else if (a === "--login") args.login = true;
  else if (a === "--no-wait") args.noWait = true;
  else if (a === "--login-finish") args.loginFinish = true;
  else if (a.startsWith("--")) die(`error: unknown flag ${a}`);
  else if (!args.file) args.file = a;
  else die(`error: unexpected argument ${a}`);
}

const base = (args.baseUrl || process.env.SLUGPOST_BASE_URL || "https://slugpost.com").replace(/\/+$/, "");
const visibility = args.unlisted ? "unlisted" : args.visibility;

function die(msg) {
  console.error(msg);
  process.exit(1);
}

function configDir() { return path.join(os.homedir(), ".config", "slugpost"); }
function credentialsPath() { return path.join(configDir(), "credentials.json"); }
function pendingPath() { return path.join(configDir(), "device-pending.json"); }

function writePrivate(p, obj) {
  fs.mkdirSync(path.dirname(p), { recursive: true, mode: 0o700 });
  fs.writeFileSync(p, JSON.stringify(obj) + "\n", { encoding: "utf8", mode: 0o600 });
  try { fs.chmodSync(p, 0o600); } catch {}
}

function findKey() {
  const env = (process.env.SLUGPOST_API_KEY || "").trim();
  if (env) return env;
  try { return String(JSON.parse(fs.readFileSync(credentialsPath(), "utf8")).api_key || "").trim(); }
  catch { return ""; }
}

function maskedKey(key) { return key.length > 13 ? `${key.slice(0, 9)}…${key.slice(-4)}` : "slugpost_…"; }

async function call(method, p, body, key = "") {
  const headers = { Accept: "application/json" };
  if (key) headers.Authorization = `Bearer ${key}`;
  let payload;
  if (body !== undefined) { headers["Content-Type"] = "application/json"; payload = JSON.stringify(body); }
  try {
    const resp = await fetch(base + p, { method, headers, body: payload });
    const text = await resp.text();
    let json = {};
    try { json = JSON.parse(text || "{}"); } catch { json = { error: text.trim() || `HTTP ${resp.status}` }; }
    return [resp.status, json];
  } catch (e) {
    return [0, { error: String(e && e.message ? e.message : e) }];
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function deviceStart() {
  return call("POST", "/api/v1/device/start", { client_name: `SlugPost skill — ${os.hostname() || "this device"} (${os.platform() || "unknown"})` })
    .then(([code, resp]) => {
      if (code !== 200 || !resp.device_code) die(`error: could not start device login (${code}): ${resp.error || "unknown"}`);
      const pending = {
        device_code: resp.device_code,
        user_code: resp.user_code,
        verification_url: resp.verification_url,
        interval: Number(resp.interval || 5),
        expires_at: Math.floor(Date.now() / 1000) + Number(resp.expires_in || 600),
        base_url: base,
      };
      writePrivate(pendingPath(), pending);
      console.log("Approve this agent on SlugPost:");
      console.log(`  1. Open: ${pending.verification_url}`);
      console.log(`  2. Check this code matches your screen: ${pending.user_code}`);
      console.log("  3. Click Approve (sign in first if asked), then come back here.");
      console.log("  (Never share this code; it expires in ~10 minutes.)");
      return pending;
    });
}

async function devicePoll(pending, timeoutSecs) {
  const interval = Number(pending.interval || 5);
  const deadline = Math.min(Date.now() / 1000 + timeoutSecs, Number(pending.expires_at || 0) || Date.now() / 1000 + timeoutSecs);
  for (;;) {
    const [code, resp] = await call("POST", "/api/v1/device/token", { device_code: pending.device_code });
    const key = resp.api_key || resp.access_token;
    if (code === 200 && key) {
      writePrivate(credentialsPath(), { api_key: key });
      try { fs.unlinkSync(pendingPath()); } catch {}
      console.log(`OK: saved API key (${maskedKey(key)}) to ${credentialsPath()}`);
      return 0;
    }
    const err = resp.error || "";
    if (err === "access_denied") { try { fs.unlinkSync(pendingPath()); } catch {} die("error: device login was denied on SlugPost — nothing was saved."); }
    if (err === "expired_token") { try { fs.unlinkSync(pendingPath()); } catch {} die("error: device code expired or already used — run --login again."); }
    if (Date.now() / 1000 >= deadline) {
      die("error: timed out waiting for approval. If the code is still valid, run --login-finish to keep waiting; otherwise run --login to start over.");
    }
    await sleep((err === "slow_down" ? interval + 5 : interval) * 1000);
  }
}

function ensureKey() {
  const key = findKey();
  if (key) return key;
  return deviceStart().then(() => {
    die(
      "No API key saved yet, so nothing was published. Approve the device above, then run:\n" +
      "  node scripts/publish.mjs --login-finish\n" +
      `After that, publish/--check-key just work. (Manual alternative: save a key from ${base}/setting/api-key into $SLUGPOST_API_KEY or ${credentialsPath()} yourself.)`
    );
  });
}

function slugify(text) {
  const s = String(text || "").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 80).replace(/-+$/g, "");
  return s || "landing-page";
}

function extract(re, html) {
  const m = html.match(re);
  return m ? m[1].replace(/<[^>]+>/g, "").trim() : "";
}

async function finish(statePath, domain, slug, post, updated) {
  let publicUrl = post.public_url || (domain ? `https://${domain}/${slug}` : `${base}/${slug}`);
  if (publicUrl.startsWith("/")) publicUrl = base + publicUrl;
  let editUrl = post.edit_url || `/${slug}/edit/${post.edit_token || ""}`;
  if (editUrl.startsWith("/")) editUrl = base + editUrl;
  const vis = post.visibility || visibility;
  const state = {
    slug: post.slug || slug,
    domain,
    public_url: publicUrl,
    edit_url: editUrl,
    post_id: post.id || "",
    visibility: vis,
    updated_at: new Date().toISOString(),
  };
  fs.writeFileSync(statePath, JSON.stringify(state, null, 2) + "\n", "utf8");
  try { fs.chmodSync(statePath, 0o600); } catch {}
  console.log(`${updated ? "Updated" : "Published"}: ${publicUrl}`);
  console.log(`Edit:    ${editUrl}`);
  console.log(`State:   ${statePath} (contains the edit link — keep it out of git)`);
  if (args.draft) {
    console.log("Note:    draft — the public URL 404s until published; preview via the edit link.");
  } else if (vis === "unlisted") {
    console.log("Note:    unlisted preview — live at the URL above but not indexed; flip with --visibility public when approved.");
    try {
      const r = await fetch(publicUrl, { headers: { "User-Agent": "slugpost-landing-skill" } });
      console.log(`Live:    HTTP ${r.status} at ${publicUrl}`);
    } catch (e) { console.log(`Live:    check failed (${e.message}) — verify the URL in a browser.`); }
    return 0;
  }
  try {
    const r = await fetch(publicUrl, { headers: { "User-Agent": "slugpost-landing-skill" } });
    console.log(`Live:    HTTP ${r.status} at ${publicUrl}`);
  } catch (e) { console.log(`Live:    check failed (${e.message}) — verify the URL in a browser.`); }
  return 0;
}

async function main() {
  if (args.loginFinish) {
    let pending;
    try { pending = JSON.parse(fs.readFileSync(pendingPath(), "utf8")); }
    catch { die("error: no pending device login found — run: node scripts/publish.mjs --login --no-wait"); }
    return devicePoll(pending, Math.max(0, Number(pending.expires_at || 0) - Date.now() / 1000));
  }
  if (args.login || args.noWait) {
    const pending = await deviceStart();
    if (args.noWait) { console.log("Next, after the user approves: node scripts/publish.mjs --login-finish"); return 0; }
    return devicePoll(pending, Math.max(0, pending.expires_at - Math.floor(Date.now() / 1000)));
  }
  if (args.checkKey) {
    const key = await ensureKey();
    const [code, resp] = await call("GET", "/api/v1/posts", undefined, key);
    if (code === 200) { console.log(`OK: API key valid (${maskedKey(key)}); ${resp.count || 0} post(s) on this account at ${base}`); return 0; }
    if (code === 401) die(`error: API key rejected (401) for ${maskedKey(key)} — regenerate and re-save it: ${base}/setting/api-key`);
    die(`error: key check failed (${code}): ${resp.error || "unknown"}`);
  }
  if (!args.file) die("error: html_file is required unless --check-key/--login is given");

  const p = path.resolve(args.file);
  if (!fs.existsSync(p)) die(`error: no such file: ${args.file}`);
  const raw = fs.readFileSync(p);
  if (raw.length > MAX_BYTES) {
    die(`error: ${args.file} is ${(raw.length / 1e6).toFixed(1)} MB — over the safe publish size (~1.9 MB).\nMove images/video behind https:// URLs instead of embedding them.`);
  }
  const html = raw.toString("utf8");
  if (!html.toLowerCase().includes("</html>")) {
    console.error("warning: file has no closing </html> — SlugPost serves it as-is and the\nview counter needs </body>; fix the document shape.");
  }
  const key = await ensureKey();
  const title = args.title || extract(/<title[^>]*>(.*?)<\/title>/is, html) || extract(/<h1[^>]*>(.*?)<\/h1>/is, html);
  const description = args.description || extract(/<meta[^>]+name=["']description["'][^>]+content=["']([^"']*)/i, html);
  const status = args.draft ? "draft" : "published";

  const statePath = path.resolve(args.state);
  let state = {};
  try { state = JSON.parse(fs.readFileSync(statePath, "utf8")); } catch {}
  const domain = args.domain || state.domain || "";
  const slug = args.slug || state.slug || slugify(title || path.basename(p, path.extname(p)));
  const explicitSlug = Boolean(args.slug);
  const q = domain ? `?domain=${domain}` : "";

  if (state.slug && !args.slug && (state.domain || "") === domain) {
    const [code] = await call("GET", `/api/v1/posts/${slug}${q}`, undefined, key);
    if (code === 200) {
      const [uc, resp] = await call("PUT", `/api/v1/posts/${slug}${q}`, { content: html, format: "html", status, visibility }, key);
      if (uc === 200 && resp.success) return finish(statePath, domain, slug, resp.post || {}, true);
      die(`error: update failed (${uc}): ${resp.error || "unknown"}`);
    }
  }

  const candidates = explicitSlug ? [slug] : [slug, `${slug}-2`, `${slug}-3`];
  for (const cand of candidates) {
    // State file lost/moved? If our own post already lives at this slug,
    // adopt and update it instead of spamming a suffixed duplicate.
    const [gcode] = await call("GET", `/api/v1/posts/${cand}${q}`, undefined, key);
    if (gcode === 200) {
      const [uc, uresp] = await call("PUT", `/api/v1/posts/${cand}${q}`, { content: html, format: "html", status, visibility }, key);
      if (uc === 200 && uresp.success) return finish(statePath, domain, cand, uresp.post || {}, true);
      die(`error: update failed (${uc}): ${uresp.error || "unknown"}`);
    }
    const body = { content: html, format: "html", title, slug: cand, description: String(description).slice(0, 500), status, visibility };
    if (domain) body.domain = domain;
    const [code, resp] = await call("POST", "/api/v1/posts", body, key);
    if (code === 201 && resp.success) return finish(statePath, domain, cand, resp.post || {}, false);
    if (code === 409 && cand !== candidates[candidates.length - 1]) continue;
    die(`error: publish failed (${code}): ${resp.error || "unknown"}`);
  }
  return 1;
}

main().then((code) => process.exit(code || 0)).catch((e) => die(`error: ${e && e.message ? e.message : e}`));
