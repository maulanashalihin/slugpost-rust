"""Publish (or update) a self-contained landing-page HTML file on SlugPost.

Usage:
  python scripts/publish.py landing/index.html --title "Acme — Widgets" \
      [--description "…"] [--slug acme] [--domain blog.example.com] [--draft]
  python scripts/publish.py --check-key        # validate the saved API key (masked) without publishing
  python scripts/publish.py --login            # device login: approve in browser, key saved for you
  python scripts/publish.py --login --no-wait  # start login, print the approval URL/code, exit
  python scripts/publish.py --login-finish     # after approval: collect the key and save it

Authentication (in order):
  * $SLUGPOST_API_KEY, else ~/.config/slugpost/credentials.json
    ({"api_key": "slugpost_…"}, mode 0600). The key is never printed in full.
  * No saved key? Publishing/checking starts a device login instead: it
    prints a slugpost.com approval URL + short code, and `--login-finish`
    collects the minted key into the credentials file. The user approves
    in their browser; nobody copies a key through chat.

What it does:
  * First run for a project: POST /api/v1/posts (format "html").
    Repeat runs: GET the slug remembered in the state file
    (.slugpost-landing.json, next to where you run this; mode 0600 — it holds
    the edit token, keep it out of git) and PUT an update in place.
  * Prints the public URL, the edit URL, and a live-URL check line.

Base URL: --base-url, else $SLUGPOST_BASE_URL, else https://slugpost.com.
Stdlib only — no dependencies.
"""
import argparse
import json
import os
import platform
import re
import socket
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

MAX_BYTES = 1_900_000  # server caps request bodies at 3 MB; stay well under it.


def slugify(text: str) -> str:
    s = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    return s[:80].strip("-") or "landing-page"


def extract(pattern: str, html: str) -> str:
    m = re.search(pattern, html, re.I | re.S)
    if not m:
        return ""
    return re.sub(r"<[^>]+>", "", m.group(1)).strip()


def call(base: str, key: str, method: str, path: str, body=None):
    data = None
    headers = {"Accept": "application/json"}
    if key:
        headers["Authorization"] = f"Bearer {key}"
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=60) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8") or "{}")
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", "replace")
        try:
            err = json.loads(raw).get("error", raw.strip())
        except Exception:
            err = raw.strip() or f"HTTP {e.code}"
        return e.code, {"error": err}


def config_dir() -> Path:
    return Path.home() / ".config" / "slugpost"


def credentials_path() -> Path:
    return config_dir() / "credentials.json"


def pending_path() -> Path:
    return config_dir() / "device-pending.json"


def write_private(path: Path, obj) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(path.parent, 0o700)
    except OSError:
        pass
    path.write_text(json.dumps(obj) + "\n", encoding="utf-8")
    try:
        os.chmod(path, 0o600)
    except OSError:
        pass


def find_key() -> str:
    env = os.environ.get("SLUGPOST_API_KEY", "").strip()
    if env:
        return env
    try:
        data = json.loads(credentials_path().read_text(encoding="utf-8"))
        return str(data.get("api_key", "")).strip()
    except Exception:
        return ""


def masked_key(key: str) -> str:
    return f"{key[:9]}…{key[-4:]}" if len(key) > 13 else "slugpost_…"


def save_credentials(key: str) -> None:
    write_private(credentials_path(), {"api_key": key})


def device_start(base: str) -> dict:
    host = socket.gethostname() or "this device"
    client_name = f"SlugPost skill — {host} ({platform.system() or 'unknown'})"
    code, resp = call(base, "", "POST", "/api/v1/device/start", {"client_name": client_name})
    if code != 200 or not resp.get("device_code"):
        sys.exit(f"error: could not start device login ({code}): {resp.get('error', 'unknown')}")
    pending = {
        "device_code": resp["device_code"],
        "user_code": resp["user_code"],
        "verification_url": resp["verification_url"],
        "interval": int(resp.get("interval") or 5),
        "expires_at": int(time.time()) + int(resp.get("expires_in") or 600),
        "base_url": base,
    }
    write_private(pending_path(), pending)
    print("Approve this agent on SlugPost:")
    print(f"  1. Open: {pending['verification_url']}")
    print(f"  2. Check this code matches your screen: {pending['user_code']}")
    print("  3. Click Approve (sign in first if asked), then come back here.")
    print("  (Never share this code; it expires in ~10 minutes.)")
    return pending


def load_pending() -> dict:
    try:
        return json.loads(pending_path().read_text(encoding="utf-8"))
    except Exception:
        sys.exit("error: no pending device login found — run: python scripts/publish.py --login --no-wait")


def device_poll(pending: dict, timeout_secs: float) -> int:
    base = pending.get("base_url") or "https://slugpost.com"
    interval = int(pending.get("interval") or 5)
    deadline = min(time.time() + timeout_secs, float(pending.get("expires_at") or 0) or time.time() + timeout_secs)
    while True:
        code, resp = call(base, "", "POST", "/api/v1/device/token", {"device_code": pending["device_code"]})
        if code == 200 and (resp.get("api_key") or resp.get("access_token")):
            key = resp.get("api_key") or resp.get("access_token")
            save_credentials(key)
            try:
                pending_path().unlink()
            except OSError:
                pass
            print(f"OK: saved API key ({masked_key(key)}) to {credentials_path()}")
            return 0
        err = resp.get("error", "")
        if err == "access_denied":
            try:
                pending_path().unlink()
            except OSError:
                pass
            sys.exit("error: device login was denied on SlugPost — nothing was saved.")
        if err == "expired_token":
            try:
                pending_path().unlink()
            except OSError:
                pass
            sys.exit("error: device code expired or already used — run --login again.")
        if time.time() >= deadline:
            sys.exit(
                "error: timed out waiting for approval. If the code is still valid, "
                "run --login-finish to keep waiting; otherwise run --login to start over."
            )
        time.sleep(interval + 5 if err == "slow_down" else interval)


def ensure_key(base: str) -> str:
    """Saved key, or start a device login and stop with instructions."""
    key = find_key()
    if key:
        return key
    device_start(base)
    sys.exit(
        "No API key saved yet, so nothing was published. Approve the device above, then run:\n"
        "  python scripts/publish.py --login-finish\n"
        "After that, publish/--check-key just work. (Manual alternative: save a key from "
        f"{base}/setting/api-key into $SLUGPOST_API_KEY or {credentials_path()} yourself.)"
    )


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("html_file", nargs="?", default="")
    ap.add_argument("--title", default="")
    ap.add_argument("--description", default="")
    ap.add_argument("--slug", default="")
    ap.add_argument("--domain", default="")
    ap.add_argument("--base-url", default="")
    ap.add_argument("--state", default=".slugpost-landing.json")
    ap.add_argument("--draft", action="store_true", help="publish as draft (invisible until published)")
    ap.add_argument("--visibility", choices=["public", "unlisted"], default="public")
    ap.add_argument("--unlisted", action="store_true", help="publish/update as unlisted preview (live URL, not indexed)")
    ap.add_argument("--check-key", action="store_true", help="validate the resolved API key against the server (masked output) and exit")
    ap.add_argument("--login", action="store_true", help="device login: start approval flow and poll until approved")
    ap.add_argument("--no-wait", action="store_true", help="with --login: print the approval URL/code and exit (agent two-step flow)")
    ap.add_argument("--login-finish", action="store_true", help="collect a previously started (--no-wait) device login")
    args = ap.parse_args()

    base = (args.base_url or os.environ.get("SLUGPOST_BASE_URL") or "https://slugpost.com").rstrip("/")

    if args.login_finish:
        pending = load_pending()
        return device_poll(pending, max(0.0, float(pending.get("expires_at") or 0) - time.time()))
    if args.login or args.no_wait:
        pending = device_start(base)
        if args.no_wait:
            print("Next, after the user approves: python scripts/publish.py --login-finish")
            return 0
        return device_poll(pending, float(pending["expires_at"] - int(time.time())))

    if args.check_key:
        key = ensure_key(base)
        code, resp = call(base, key, "GET", "/api/v1/posts")
        if code == 200:
            print(f"OK: API key valid ({masked_key(key)}); {resp.get('count', 0)} post(s) on this account at {base}")
            return 0
        if code == 401:
            sys.exit(f"error: API key rejected (401) for {masked_key(key)} — regenerate and re-save it: {base}/setting/api-key")
        sys.exit(f"error: key check failed ({code}): {resp.get('error', 'unknown')}")

    if not args.html_file:
        ap.error("html_file is required unless --check-key/--login is given")

    path = Path(args.html_file)
    if not path.is_file():
        sys.exit(f"error: no such file: {path}")
    raw = path.read_bytes()
    if len(raw) > MAX_BYTES:
        sys.exit(
            f"error: {path} is {len(raw) / 1e6:.1f} MB — over the safe publish size (~1.9 MB).\n"
            "Move images/video behind https:// URLs instead of embedding them."
        )
    html = raw.decode("utf-8", "replace")
    if "</html>" not in html.lower():
        print("warning: file has no closing </html> — SlugPost serves it as-is and the\n"
              "view counter needs </body>; fix the document shape.", file=sys.stderr)

    key = ensure_key(base)

    title = args.title or extract(r"<title[^>]*>(.*?)</title>", html) or extract(r"<h1[^>]*>(.*?)</h1>", html)
    description = args.description or extract(r'<meta[^>]+name=["\']description["\'][^>]+content=["\']([^"\']*)', html)
    status = "draft" if args.draft else "published"
    visibility = "unlisted" if args.unlisted else args.visibility

    state_path = Path(args.state)
    state = {}
    if state_path.is_file():
        try:
            state = json.loads(state_path.read_text(encoding="utf-8"))
        except Exception:
            state = {}
    domain = args.domain or str(state.get("domain", ""))
    slug = args.slug or str(state.get("slug", "")) or slugify(title or path.stem)
    explicit_slug = bool(args.slug)
    q = f"?domain={domain}" if domain else ""

    # Update path: the remembered slug still resolves to a post we own.
    if state.get("slug") and not args.slug and str(state.get("domain", "")) == domain:
        code, existing = call(base, key, "GET", f"/api/v1/posts/{slug}{q}")
        if code == 200:
            code, resp = call(base, key, "PUT", f"/api/v1/posts/{slug}{q}",
                              {"content": html, "format": "html", "status": status, "visibility": visibility})
            if code == 200 and resp.get("success"):
                post = resp.get("post", {})
                return finish(base, state_path, domain, slug, post, updated=True, draft=args.draft, visibility=visibility)
            sys.exit(f"error: update failed ({code}): {resp.get('error', 'unknown')}")

    # Create path. Auto-derived slugs get -2/-3 retries on collision.
    candidates = [slug] if explicit_slug else [slug, f"{slug}-2", f"{slug}-3"]
    for cand in candidates:
        # State file lost/moved? If our own post already lives at this slug,
        # adopt and update it instead of spamming a suffixed duplicate.
        gcode, _ = call(base, key, "GET", f"/api/v1/posts/{cand}{q}")
        if gcode == 200:
            code, resp = call(base, key, "PUT", f"/api/v1/posts/{cand}{q}",
                              {"content": html, "format": "html", "status": status, "visibility": visibility})
            if code == 200 and resp.get("success"):
                return finish(base, state_path, domain, cand, resp.get("post", {}), updated=True, draft=args.draft, visibility=visibility)
            sys.exit(f"error: update failed ({code}): {resp.get('error', 'unknown')}")
        body = {
            "content": html,
            "format": "html",
            "title": title,
            "slug": cand,
            "description": description[:500],
            "status": status,
            "visibility": visibility,
        }
        if domain:
            body["domain"] = domain
        code, resp = call(base, key, "POST", "/api/v1/posts", body)
        if code == 201 and resp.get("success"):
            return finish(base, state_path, domain, cand, resp.get("post", {}), updated=False, draft=args.draft, visibility=visibility)
        if code == 409 and cand != candidates[-1]:
            continue
        sys.exit(f"error: publish failed ({code}): {resp.get('error', 'unknown')}")
    return 1


def finish(base, state_path, domain, slug, post, updated, draft, visibility="public"):
    public_url = post.get("public_url") or (f"https://{domain}/{slug}" if domain else f"{base}/{slug}")
    if public_url.startswith("/"):
        public_url = base + public_url
    edit_url = post.get("edit_url", f"/{slug}/edit/{post.get('edit_token', '')}")
    if edit_url.startswith("/"):
        edit_url = base + edit_url
    state = {
        "slug": post.get("slug", slug),
        "domain": domain,
        "public_url": public_url,
        "edit_url": edit_url,
        "post_id": post.get("id", ""),
        "visibility": post.get("visibility", visibility),
        "updated_at": datetime.now(timezone.utc).isoformat(),
    }
    state_path.write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8")
    try:
        os.chmod(state_path, 0o600)
    except OSError:
        pass
    verb = "Updated" if updated else "Published"
    print(f"{verb}: {public_url}")
    print(f"Edit:    {edit_url}")
    print(f"State:   {state_path} (contains the edit link — keep it out of git)")
    if draft:
        print("Note:    draft — the public URL 404s until published; preview via the edit link.")
    elif post.get("visibility", visibility) == "unlisted":
        print("Note:    unlisted preview — live at the URL above but not indexed; flip with --visibility public when approved.")
    else:
        try:
            req = urllib.request.Request(public_url, headers={"User-Agent": "slugpost-landing-skill"})
            with urllib.request.urlopen(req, timeout=30) as resp:
                print(f"Live:    HTTP {resp.status} at {public_url}")
        except Exception as e:
            print(f"Live:    check failed ({e}) — verify the URL in a browser.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
