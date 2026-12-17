//! File-backed blog: markdown posts from `blog/` rendered at /blog.
//! One `*.md` file per post, YAML-ish front matter (title/date/
//! description) parsed by hand — no new dependencies. Files are read
//! per request (tiny content, low traffic), so editing a post in dev
//! shows up without a rebuild; production syncs the dir at deploy.

use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};

use super::{AppState, Ctx};
use crate::{markdown, templates};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/blog", get(index))
        .route("/blog/{slug}", get(show))
}

/// Same edge-cache policy as the static pages (see pages.rs): blog
/// content only changes at deploy time, when the deploy purges it.
const STATIC_PAGE: [(header::HeaderName, &str); 1] =
    [(header::CACHE_CONTROL, "public, max-age=86400, s-maxage=86400")];

#[derive(Clone)]
struct PostMeta {
    slug: String,
    title: String,
    date: String,
    description: String,
}

/// Slugs are bare filenames: lowercase ASCII words joined by hyphens.
/// Anything else (dots, slashes, percent-decoded traversal) is
/// rejected before a path is ever built.
fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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
    let get = |k: &str| meta.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
    let title = get("title").filter(|t| !t.is_empty()).unwrap_or_else(|| {
        // Fall back to the first `# Heading`, else the slug itself.
        body.lines()
            .find_map(|l| l.trim().strip_prefix("# "))
            .map(|h| h.trim().to_string())
            .unwrap_or_else(|| slug.to_string())
    });
    PostMeta {
        slug: slug.to_string(),
        title,
        date: get("date").unwrap_or_default(),
        description: get("description").unwrap_or_default(),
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

fn not_found(ctx: &Ctx) -> Response {
    let body = templates::s(templates::ErrorT { code: 404, title: "Page not found.".into() });
    (
        StatusCode::NOT_FOUND,
        Html(templates::slug_page_with_title(
            &ctx.csrf,
            "404 — SlugPost",
            super::posts::slug_user(ctx),
            "blog",
            body,
        )),
    )
        .into_response()
}

async fn index(State(s): State<AppState>, ctx: Ctx) -> Response {
    let posts: Vec<templates::BlogCard> = list_posts(&s.blog_dir)
        .into_iter()
        .map(|p| templates::BlogCard { slug: p.slug, title: p.title, date: p.date, description: p.description })
        .collect();
    let has_posts = !posts.is_empty();
    let body = templates::slug_page_with_title(
        &ctx.csrf,
        "Blog — SlugPost",
        super::posts::slug_user(&ctx),
        "blog",
        templates::s(templates::BlogIndexT { posts, has_posts }),
    );
    (STATIC_PAGE, Html(body)).into_response()
}

async fn show(State(s): State<AppState>, ctx: Ctx, Path(slug): Path<String>) -> Response {
    if !valid_slug(&slug) {
        return not_found(&ctx);
    }
    let path = format!("{}/{slug}.md", s.blog_dir.trim_end_matches('/'));
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return not_found(&ctx);
    };
    let (meta, body) = split_front_matter(&raw);
    let m = meta_of(&slug, &meta, body);
    let frag = templates::s(templates::BlogPostT {
        title: m.title.clone(),
        date: m.date.clone(),
        description: m.description.clone(),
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
    (STATIC_PAGE, Html(page)).into_response()
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use axum::http::StatusCode;

    #[tokio::test]
    async fn index_lists_and_post_renders() {
        let mut t = testsupport::T::new(true);
        let (s, b) = t.get("/blog").await;
        assert!(s == StatusCode::OK && b.contains("Sample Post") && b.contains("/blog/sample-post"), "{s}");
        let (s, b) = t.get("/blog/sample-post").await;
        assert!(s == StatusCode::OK && b.contains("Hello Blog") && b.contains("<h1"), "{s}");
    }

    #[tokio::test]
    async fn missing_and_traversal_404() {
        let mut t = testsupport::T::new(true);
        let (s, _) = t.get("/blog/does-not-exist").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = t.get("/blog/%2e%2e%2fsecret").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = t.get("/blog/..%2f..%2fREADME").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
}
