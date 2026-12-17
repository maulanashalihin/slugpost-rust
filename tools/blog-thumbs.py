#!/usr/bin/env python3
"""Generate 1200x630 blog thumbnails from blog/*.md front matter.

Astro-style OG images: one JPEG per post at
web/public/blog-thumbs/<slug>.jpg, rendered from the same front
matter the Rust handler parses (title/date/category, same slug and
title-fallback rules). Runs at deploy time — prompts/update-systemd.txt
step 3 invokes it before the release build/upload, and the outputs
travel with the whole-dir web/public/ sync. Generated files are
committed to git like the other web/public images.

Requires Pillow (`python3 -m pip install pillow`). Stale thumbnails
(post deleted) are pruned so the output dir mirrors blog/ exactly.
"""

import argparse
import re
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

W, H = 1200, 630
MARGIN = 72
INK = (23, 23, 23)
SECONDARY = (115, 115, 115)
BLUE = (37, 99, 235)        # slugpost-600
BLUE_500 = (59, 130, 246)   # tailwind blue-500 (homepage "Post")
BLUE_DARK = (29, 78, 216)   # slugpost-700
SLATE = (15, 23, 42)        # slate-900 (homepage "Slug")
BLUE_BG = (239, 246, 255)   # slugpost-50
BORDER = (228, 228, 228)
BG = (255, 255, 255)

SLUG_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,99}$")
MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun",
          "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]

BOLD_CANDIDATES = [
    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
]
REG_CANDIDATES = [
    "/System/Library/Fonts/Supplemental/Arial.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
]


def load_font(candidates, size):
    for path in candidates:
        try:
            return ImageFont.truetype(path, size)
        except OSError:
            continue
    try:
        return ImageFont.load_default(size=size)
    except TypeError:
        return ImageFont.load_default()


def format_date(date):
    """Mirror handler::blog::format_date ('2026-12-17' -> '17 Dec 2026')."""
    parts = date.split("-")
    if len(parts) != 3:
        return date
    y, m, d = parts
    try:
        month = int(m)
    except ValueError:
        return date
    if not 1 <= month <= 12 or not d:
        return date
    return f"{d.lstrip('0') or '0'} {MONTHS[month - 1]} {y}"


def parse_post(path):
    """Front matter + body, mirroring split_front_matter/meta_of."""
    raw = path.read_text(encoding="utf-8")
    meta = {}
    body = raw
    lines = raw.splitlines(keepends=True)
    if lines and lines[0].strip() == "---":
        pos = len(lines[0])
        body = raw
        for line in lines[1:]:
            t = line.strip()
            if t == "---":
                body = raw[pos + len(line):]
                break
            if ":" in t:
                k, v = t.split(":", 1)
                meta[k.strip()] = v.strip().strip('"')
            pos += len(line)
    slug = path.stem
    title = meta.get("title") or None
    if not title:
        for line in body.splitlines():
            s = line.strip()
            if s.startswith("# "):
                title = s[2:].strip()
                break
    return {
        "slug": slug,
        "title": title or slug,
        "date_display": format_date(meta.get("date", "")),
        "category": meta.get("category", ""),
    }


def wrap(draw, text, font, max_width):
    lines, cur = [], ""
    for word in text.split():
        # Break a single over-wide word by characters.
        while draw.textlength(word, font=font) > max_width and len(word) > 1:
            cut = 1
            while cut < len(word) and draw.textlength(word[:cut + 1], font=font) <= max_width:
                cut += 1
            if cur:
                lines.append(cur)
                cur = ""
            lines.append(word[:cut])
            word = word[cut:]
        trial = f"{cur} {word}".strip()
        if cur and draw.textlength(trial, font=font) > max_width:
            lines.append(cur)
            cur = word
        else:
            cur = trial
    if cur:
        lines.append(cur)
    return lines


def load_brand_icon(height=40):
    """Homepage logo (web/templates/slug_layout.stpl): the icon PNG at
    header height next to the Slug/Post wordmark. None -> caller falls
    back to a plain blue square."""
    root = Path(__file__).resolve().parent.parent
    for name in ("slugpost-icon-new-48.png", "slugpost-favicon-new.png"):
        p = root / "web" / "public" / name
        if p.is_file():
            icon = Image.open(p).convert("RGBA")
            w = round(icon.width * height / icon.height)
            return icon.resize((w, height), Image.LANCZOS)
    return None


def render(post, out_path):
    img = Image.new("RGB", (W, H), BG)
    draw = ImageDraw.Draw(img)
    draw.rectangle([24, 24, W - 24, H - 24], outline=BORDER, width=2)

    small_font = load_font(REG_CANDIDATES, 27)

    # Brand row: homepage lockup — icon + "Slug" (slate-900) +
    # "Post" (blue-500), matching web/templates/slug_layout.stpl.
    icon = load_brand_icon()
    if icon is not None:
        img.paste(icon, (MARGIN, 56), icon)
        word_x = MARGIN + icon.width + 14
    else:
        draw.rounded_rectangle([MARGIN, 68, MARGIN + 16, 84], radius=4, fill=BLUE)
        word_x = MARGIN + 32
    word_font = load_font(BOLD_CANDIDATES, 31)
    draw.text((word_x, 60), "Slug", font=word_font, fill=SLATE, anchor="la")
    word_x += draw.textlength("Slug", font=word_font)
    draw.text((word_x, 60), "Post", font=word_font, fill=BLUE_500, anchor="la")

    y = 150
    if post["category"]:
        pill_font = load_font(BOLD_CANDIDATES, 27)
        label = post["category"]
        tw = draw.textlength(label, font=pill_font)
        pad_x, pad_y = 20, 9
        draw.rounded_rectangle(
            [MARGIN, y, MARGIN + tw + pad_x * 2, y + 27 + pad_y * 2],
            radius=(27 + pad_y * 2) // 2, fill=BLUE_BG,
        )
        draw.text((MARGIN + pad_x, y + pad_y - 3), label,
                  font=pill_font, fill=BLUE_DARK, anchor="la")
        y += 27 + pad_y * 2 + 34

    draw.rectangle([MARGIN, y, MARGIN + 58, y + 9], fill=BLUE)
    y += 38

    max_w = W - MARGIN * 2
    lines = None
    for size in (66, 60, 54, 48, 42):
        font = load_font(BOLD_CANDIDATES, size)
        lines = wrap(draw, post["title"], font, max_w)
        if len(lines) <= 4:
            break
    if len(lines) > 4:
        lines = lines[:4]
        lines[-1] = lines[-1].rstrip(" .,:;") + "…"
    line_h = int(font.size * 1.16)
    for line in lines:
        draw.text((MARGIN, y), line, font=font, fill=INK, anchor="la")
        y += line_h

    foot_y = H - MARGIN - 6
    draw.text((MARGIN, foot_y), post["date_display"],
              font=small_font, fill=SECONDARY, anchor="la")
    draw.text((W - MARGIN, foot_y), "slugpost.com/blog",
              font=small_font, fill=SECONDARY, anchor="ra")

    out_path.parent.mkdir(parents=True, exist_ok=True)
    img.save(out_path, "JPEG", quality=88, optimize=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--blog", default="blog", help="posts dir (default: blog)")
    ap.add_argument("--out", default="web/public/blog-thumbs",
                    help="thumbnail dir (default: web/public/blog-thumbs)")
    args = ap.parse_args()

    blog_dir = Path(args.blog)
    out_dir = Path(args.out)
    if not blog_dir.is_dir():
        print(f"error: blog dir not found: {blog_dir}", file=sys.stderr)
        return 1

    slugs = set()
    for path in sorted(blog_dir.glob("*.md")):
        if not SLUG_RE.match(path.stem):
            print(f"skip (invalid slug): {path.name}")
            continue
        post = parse_post(path)
        out = out_dir / f"{path.stem}.jpg"
        render(post, out)
        slugs.add(path.stem)
        print(f"thumb: {out}  ({post['title']!r})")

    # Prune thumbnails whose post no longer exists.
    if out_dir.is_dir():
        for old in sorted(out_dir.glob("*.jpg")):
            if old.stem not in slugs:
                old.unlink()
                print(f"pruned stale thumb: {old}")

    print(f"done: {len(slugs)} thumbnail(s) in {out_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
