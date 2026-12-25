//! File-backed blog: markdown posts from `blog/` rendered at /blog.
//! One `*.md` file per post, YAML-ish front matter (title/date/
//! description/category, optional `featured: true` pin) parsed by
//! hand — no new dependencies. Files are read per request (tiny
//! content, low traffic), so editing a post in dev shows up without
//! a rebuild; production syncs the dir at deploy.

use std::path::Path as FsPath;

use ntex::http::{header, StatusCode};
use ntex::web::{self, HttpRequest, HttpResponse};

use super::{html, Ctx, WorkerState};
use crate::{markdown, templates};

pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(web::resource("/blog").route(web::get().to_with_state(index)));
    cfg.service(web::resource("/blog/{slug}").route(web::get().to_with_state(show)));
}

/// Same edge-cache policy as the static pages (see pages.rs): blog
/// content only changes at deploy time, when the deploy purges it.
/// Dev gets no-store instead, so template/content edits are visible
/// on a plain refresh (a cached day-old page looks like a lost edit).
const STATIC_CACHE: &str = "public, max-age=86400, s-maxage=86400";
const DEV_CACHE: &str = "no-store";

fn page_cache(s: &WorkerState) -> &'static str {
    if s.cfg.env == "prod" {
        STATIC_CACHE
    } else {
        DEV_CACHE
    }
}

fn cached_html(s: &WorkerState, body: String) -> HttpResponse {
    let mut r = html(body);
    r.headers_mut()
        .insert(header::CACHE_CONTROL, page_cache(s).parse().unwrap());
    r
}

#[derive(Clone)]
struct PostMeta {
    slug: String,
    title: String,
    date: String,
    date_display: String,
    description: String,
    category: String,
    /// Pinned headline post (`featured: true` in front matter). At
    /// most one wins: the first pinned post in sort order.
    featured: bool,
    reading_mins: usize,
}

/// "2026-12-17" -> "17 Dec 2026"; anything unparsable passes through.
fn format_date(date: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut it = date.split('-');
    let (Some(y), Some(m), Some(d)) = (it.next(), it.next(), it.next()) else {
        return date.to_string();
    };
    let Ok(m) = m.parse::<usize>() else {
        return date.to_string();
    };
    if !(1..=12).contains(&m) || d.is_empty() {
        return date.to_string();
    }
    format!("{} {} {}", d.trim_start_matches('0'), MONTHS[m - 1], y)
}

/// Build-time thumbnail for a post, if the deploy generated one
/// (`tools/blog-thumbs.py` → `web/public/blog-thumbs/<slug>.jpg`).
/// Missing file = text-only card/article, never a broken image.
fn thumb_for(public_dir: &str, slug: &str) -> (String, bool) {
    let path = FsPath::new(public_dir)
        .join("blog-thumbs")
        .join(format!("{slug}.jpg"));
    if path.is_file() {
        (format!("/public/blog-thumbs/{slug}.jpg"), true)
    } else {
        (String::new(), false)
    }
}

fn to_card(p: &PostMeta, public_dir: &str) -> templates::BlogCard {
    let (thumb, has_thumb) = thumb_for(public_dir, &p.slug);
    templates::BlogCard {
        slug: p.slug.clone(),
        title: p.title.clone(),
        date: p.date.clone(),
        date_display: p.date_display.clone(),
        description: p.description.clone(),
        category: p.category.clone(),
        has_category: !p.category.is_empty(),
        thumb,
        has_thumb,
        reading_mins: p.reading_mins,
    }
}

/// Slugs are bare filenames: lowercase ASCII words joined by hyphens.
/// Anything else (dots, slashes, percent-decoded traversal) is
/// rejected before a path is ever built.
fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && s.as_bytes()[0].is_ascii_alphanumeric()
}

/// Split a leading `---` front-matter block into key/value pairs and
/// the remaining body. No closing fence (or no fence at all) means
/// the whole file is body.
fn split_front_matter(raw: &str) -> (Vec<(String, String)>, &str) {
    let mut meta: Vec<(String, String)> = Vec::new();
    let mut pos = 0usize;
    let mut first = true;
    for line in raw.split_inclusive('\n') {
        let t = line.trim();
        if first {
            first = false;
            if t != "---" {
                return (meta, raw);
            }
            pos += line.len();
            continue;
        }
        if t == "---" {
            return (meta, &raw[pos + line.len()..]);
        }
        if let Some((k, v)) = t.split_once(':') {
            meta.push((k.trim().to_string(), v.trim().trim_matches('"').to_string()));
        }
        pos += line.len();
    }
    (meta, raw)
}

fn meta_of(slug: &str, meta: &[(String, String)], body: &str) -> PostMeta {
    let get = |k: &str| {
        meta.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
    };
    let title = get("title").filter(|t| !t.is_empty()).unwrap_or_else(|| {
        // Fall back to the first `# Heading`, else the slug itself.
        body.lines()
            .find_map(|l| l.trim().strip_prefix("# "))
            .map(|h| h.trim().to_string())
            .unwrap_or_else(|| slug.to_string())
    });
    let date = get("date").unwrap_or_default();
    PostMeta {
        slug: slug.to_string(),
        title,
        date_display: format_date(&date),
        date,
        description: get("description").unwrap_or_default(),
        category: get("category").unwrap_or_default(),
        featured: get("featured").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        reading_mins: body.split_whitespace().count().div_ceil(200).max(1),
    }
}

/// Every valid post in the blog dir, newest first (date, then title).
fn list_posts(dir: &str) -> Vec<PostMeta> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(slug) = name.strip_suffix(".md") else {
            continue;
        };
        if !valid_slug(slug) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let (meta, body) = split_front_matter(&raw);
        out.push(meta_of(slug, &meta, body));
    }
    out.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.title.cmp(&b.title)));
    out
}

fn not_found(ctx: &Ctx) -> HttpResponse {
    let body = templates::s(templates::ErrorT {
        code: 404,
        title: "Page not found.".into(),
    });
    HttpResponse::Ok()
        .status(StatusCode::NOT_FOUND)
        .content_type("text/html; charset=utf-8")
        .body(templates::slug_page_with_title(
            &ctx.csrf,
            "404 — SlugPost",
            super::posts::slug_user(ctx),
            "blog",
            body,
        ))
}

async fn index(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let all = list_posts(&s.blog_dir);
    // Headline = the pinned post (`featured: true`) if present, else
    // the newest. Without a pin, same-date posts fall back to the
    // title tie-break — which made a digit-leading title ("1,010…")
    // the accidental hero; the pin makes the choice editorial.
    let pick = all
        .iter()
        .position(|p| p.featured)
        .or(Some(0))
        .filter(|&i| i < all.len());
    let (featured, has_featured) = match pick {
        Some(i) => (to_card(&all[i], &s.public_dir), true),
        None => (templates::BlogCard::default(), false),
    };
    let rest: Vec<templates::BlogCard> = all
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != pick)
        .map(|(_, p)| to_card(p, &s.public_dir))
        .collect();
    let has_posts = !rest.is_empty();
    let body = templates::slug_page_with_title(
        &ctx.csrf,
        "Blog — SlugPost",
        super::posts::slug_user(&ctx),
        "blog",
        templates::s(templates::BlogIndexT {
            featured,
            has_featured,
            posts: rest,
            has_posts,
        }),
    );
    cached_html(s, body)
}

async fn show(
    s: &WorkerState,
    _: (),
    req: HttpRequest,
    slug: web::types::Path<String>,
) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let slug = slug.into_inner();
    if !valid_slug(&slug) {
        return not_found(&ctx);
    }
    let path = format!("{}/{slug}.md", s.blog_dir.trim_end_matches('/'));
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return not_found(&ctx);
    };
    let (meta, body) = split_front_matter(&raw);
    let m = meta_of(&slug, &meta, body);
    let listed = list_posts(&s.blog_dir);
    let next = listed
        .iter()
        .position(|p| p.slug == slug)
        .and_then(|i| listed.get(i + 1));
    let (thumb, has_thumb) = thumb_for(&s.public_dir, &slug);
    let frag = templates::s(templates::BlogPostT {
        title: m.title.clone(),
        date: m.date.clone(),
        date_display: m.date_display.clone(),
        description: m.description.clone(),
        category: m.category.clone(),
        has_category: !m.category.is_empty(),
        thumb,
        has_thumb,
        reading_mins: m.reading_mins,
        has_next: next.is_some(),
        next_slug: next.map(|p| p.slug.clone()).unwrap_or_default(),
        next_title: next.map(|p| p.title.clone()).unwrap_or_default(),
        html_content: markdown::render(body),
        code_css: markdown::code_css_light().to_string(),
        code_css_dark: markdown::code_css_dark().to_string(),
    });
    let page = templates::slug_page_with_title(
        &ctx.csrf,
        &format!("{} — SlugPost Blog", m.title),
        super::posts::slug_user(&ctx),
        "blog",
        frag,
    );
    cached_html(s, page)
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use ntex::http::StatusCode;

    #[ntex::test]
    async fn index_lists_and_post_renders() {
        let mut t = testsupport::T::new(true).await;
        let (s, b) = t.get("/blog").await;
        assert!(
            s == StatusCode::OK && b.contains("Sample Post") && b.contains("/blog/sample-post"),
            "{s}"
        );
        let (s, b) = t.get("/blog/sample-post").await;
        assert!(
            s == StatusCode::OK && b.contains("Hello Blog") && b.contains("<h1"),
            "{s}"
        );
    }

    #[ntex::test]
    async fn featured_pin_wins_over_sort_order() {
        let mut t = testsupport::T::new(true).await;
        // "Aardvark" sorts before the sample post (same date), but the
        // pinned "Zebra" must become the headline regardless.
        let dir = t.state.blog_dir.trim_end_matches('/');
        std::fs::write(
            format!("{dir}/aardvark.md"),
            "---\ntitle: Aardvark\ndate: 2026-12-17\ndescription: Sorts first.\n---\n# Aardvark\n\nBody.\n",
        )
        .unwrap();
        std::fs::write(
            format!("{dir}/zebra.md"),
            "---\ntitle: Zebra Pinned\ndate: 2026-12-17\ndescription: Pinned headline.\nfeatured: true\n---\n# Zebra Pinned\n\nBody.\n",
        )
        .unwrap();
        let (s, b) = t.get("/blog").await;
        assert_eq!(s, StatusCode::OK);
        let zebra = b.find("Zebra Pinned").expect("pinned post listed");
        let aardvark = b.find("Aardvark").expect("aardvark listed");
        let sample = b.find("Sample Post").expect("sample listed");
        assert!(
            zebra < aardvark && zebra < sample,
            "pinned post must headline: zebra@{zebra} aardvark@{aardvark} sample@{sample}"
        );
        // Both non-pinned posts still appear exactly once in the rest.
        assert_eq!(b.matches("Aardvark").count(), 1);
        assert_eq!(b.matches("Sample Post").count(), 1);
    }

    #[ntex::test]
    async fn thumbnail_is_og_image_only() {
        let mut t = testsupport::T::new(true).await;
        // Fresh public dir: no generated thumb -> generic og image.
        let (s, b) = t.get("/blog/sample-post").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            !b.contains("blog-thumbs"),
            "no thumb expected before generation"
        );
        assert!(
            b.contains("content=\"/public/og-image.webp\""),
            "default og image expected"
        );
        // Simulate deploy-time generation (tools/blog-thumbs.py output).
        // The thumb is share-only: og:image meta, never a visible <img>.
        let dir = std::path::Path::new(&t.state.public_dir).join("blog-thumbs");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sample-post.jpg"), b"fake-jpeg").unwrap();
        let (s, b) = t.get("/blog").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            b.contains("content=\"/public/blog-thumbs/sample-post.jpg\""),
            "index og:image thumb missing"
        );
        assert!(
            !b.contains("<img src=\"/public/blog-thumbs"),
            "thumb must not render visibly on index"
        );
        let (s, b) = t.get("/blog/sample-post").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            b.contains("content=\"/public/blog-thumbs/sample-post.jpg\""),
            "article og:image thumb missing"
        );
        assert!(
            b.contains("content=\"image/jpeg\""),
            "og:image type must follow the thumb"
        );
        assert!(
            !b.contains("<img src=\"/public/blog-thumbs"),
            "thumb must not render as a visible hero"
        );
    }

    #[ntex::test]
    async fn missing_and_traversal_404() {
        let mut t = testsupport::T::new(true).await;
        let (s, _) = t.get("/blog/does-not-exist").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = t.get("/blog/%2e%2e%2fsecret").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = t.get("/blog/..%2f..%2fREADME").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
}
