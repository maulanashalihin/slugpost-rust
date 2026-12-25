use ntex::http::header;
use ntex::web::{self, HttpRequest, HttpResponse};

use super::{Ctx, WorkerState};

/// SEO (port of v2 handlers/seo.go + services/seo.go). Plain XML/text —
/// the html stack's security middleware keeps handler-set Cache-Control
/// (entry-or-insert), so sitemap/rss cache 1h and robots 24h.
pub fn register(cfg: &mut web::ServiceConfig<WorkerState, ()>) {
    cfg.service(web::resource("/sitemap.xml").route(web::get().to_with_state(sitemap)));
    cfg.service(web::resource("/rss.xml").route(web::get().to_with_state(rss)));
    cfg.service(web::resource("/robots.txt").route(web::get().to_with_state(robots)));
}

fn xml_resp(body: String, max_age: u32) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("application/xml; charset=utf-8")
        .header(header::CACHE_CONTROL, format!("public, max-age={max_age}"))
        .body(body)
}

fn text_resp(body: String, max_age: u32) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, format!("public, max-age={max_age}"))
        .body(body)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// "YYYY-MM-DD HH:MM:SS" (UTC) -> "YYYY-MM-DD".
fn ymd(sqlite_dt: &str) -> String {
    sqlite_dt
        .split_once([' ', 'T'])
        .map(|(d, _)| d.to_string())
        .unwrap_or_else(|| sqlite_dt.to_string())
}

/// "YYYY-MM-DD HH:MM:SS" (UTC) -> RFC1123Z ("Mon, 02 Jan 2006 15:04:05 +0000").
fn rfc1123z(sqlite_dt: &str) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let p: Vec<&str> = sqlite_dt.split([' ', '-', ':', 'T']).collect();
    if p.len() < 6 {
        return sqlite_dt.to_string();
    }
    let (y, mo, d, h, mi, s): (i64, i64, i64, i64, i64, i64) = (
        p[0].parse().unwrap_or(1970),
        p[1].parse().unwrap_or(1),
        p[2].parse().unwrap_or(1),
        p[3].parse().unwrap_or(0),
        p[4].parse().unwrap_or(0),
        p[5].parse().unwrap_or(0),
    );
    // days since epoch (civil) → weekday (1970-01-01 was Thursday).
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let wd = DAYS[days.rem_euclid(7) as usize];
    let mon = MONS[(mo - 1).clamp(0, 11) as usize];
    format!("{wd}, {d:02} {mon} {y:04} {h:02}:{mi:02}:{s:02} +0000")
}

fn render_sitemap(
    base: &str,
    statics: &[(&str, &str, &str)],
    posts: &[(String, String)],
) -> String {
    let mut b = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    for (url, freq, prio) in statics {
        b.push_str(&format!("  <url>\n    <loc>{base}{url}</loc>\n    <changefreq>{freq}</changefreq>\n    <priority>{prio}</priority>\n  </url>\n"));
    }
    for (slug, lastmod) in posts {
        b.push_str(&format!("  <url>\n    <loc>{base}/{slug}</loc>\n    <lastmod>{lastmod}</lastmod>\n    <changefreq>weekly</changefreq>\n    <priority>0.7</priority>\n  </url>\n"));
    }
    b.push_str("</urlset>");
    b
}

fn render_rss(
    base: &str,
    title: &str,
    desc: &str,
    posts: &[(String, String, String, String)],
) -> String {
    // (slug, title, rfcdate, description30)
    let mut b = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\">\n  <channel>\n");
    b.push_str(&format!("    <title>{}</title>\n    <link>{base}</link>\n    <description>{}</description>\n    <language>en</language>\n", esc(title), esc(desc)));
    b.push_str(&format!(
        "    <atom:link href=\"{base}/rss.xml\" rel=\"self\" type=\"application/rss+xml\"/>\n"
    ));
    b.push_str(&format!(
        "    <lastBuildDate>{}</lastBuildDate>\n",
        rfc1123z(&now_rfcish())
    ));
    for (slug, title, date, d) in posts {
        b.push_str(&format!("    <item>\n      <title>{}</title>\n      <link>{base}/{slug}</link>\n      <guid isPermaLink=\"true\">{base}/{slug}</guid>\n      <pubDate>{date}</pubDate>\n", esc(title)));
        if !d.is_empty() {
            b.push_str(&format!("      <description>{}</description>\n", esc(d)));
        }
        b.push_str("    </item>\n");
    }
    b.push_str("  </channel>\n</rss>\n");
    b
}

fn now_rfcish() -> String {
    // now as sqlite-ish UTC for rfc1123z.
    let secs = now_secs();
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, mo, d) = ymd_tuple(days);
    format!(
        "{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn ymd_tuple(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

struct FeedPost {
    slug: String,
    title: String,
    date: String,
    lastmod: String,
    desc: String,
}

fn feed_posts(s: &WorkerState, domain: &str, now: i64) -> Vec<FeedPost> {
    let rows = s
        .read(|c| {
            if domain.is_empty() {
                crate::db::posts::all_visible(c, now)
            } else {
                Ok::<_, rusqlite::Error>(
                    crate::db::posts::list_by_domain(c, domain)?
                        .into_iter()
                        .filter(|p| p.is_visible(now))
                        .collect(),
                )
            }
        })
        .unwrap_or_default();
    rows.into_iter()
        .filter(|p| p.is_indexed())
        .map(|p| {
            let mut desc = p.description.clone();
            if desc.chars().count() > 300 {
                desc = desc.chars().take(300).collect();
            }
            FeedPost {
                slug: p.slug.clone(),
                title: if p.title.trim().is_empty() {
                    "Untitled".into()
                } else {
                    p.title.clone()
                },
                date: rfc1123z(&p.created_at),
                lastmod: ymd(&p.updated_at),
                desc,
            }
        })
        .collect()
}

async fn sitemap(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let now = now_secs();
    let posts = feed_posts(s, &ctx.namespace(), now);
    let items: Vec<(String, String)> = posts.into_iter().map(|p| (p.slug, p.lastmod)).collect();
    let (base, statics): (String, Vec<(&str, &str, &str)>) = match &ctx.domain {
        Some(d) => (format!("https://{}", d.host), vec![]),
        None => (
            s.cfg.base_url.trim_end_matches('/').to_string(),
            vec![
                ("/", "daily", "1.0"),
                ("/about", "monthly", "0.8"),
                ("/docs", "monthly", "0.8"),
            ],
        ),
    };
    xml_resp(render_sitemap(&base, &statics, &items), 3600)
}

async fn rss(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let now = now_secs();
    let posts = feed_posts(s, &ctx.namespace(), now);
    let items: Vec<(String, String, String, String)> = posts
        .into_iter()
        .map(|p| (p.slug, p.title, p.date, p.desc))
        .collect();
    let (base, title, desc) = match &ctx.domain {
        Some(d) => (
            format!("https://{}", d.host),
            d.host.clone(),
            format!("Publications on {}", d.host),
        ),
        None => (
            s.cfg.base_url.trim_end_matches('/').to_string(),
            "SlugPost".to_string(),
            "Publish and share your markdown files instantly with beautiful web previews"
                .to_string(),
        ),
    };
    xml_resp(render_rss(&base, &title, &desc, &items), 3600)
}

async fn robots(s: &WorkerState, _: (), req: HttpRequest) -> HttpResponse {
    let ctx = Ctx::from_request(&req);
    let body = match &ctx.domain {
        Some(d) => format!(
            "User-agent: *\nAllow: /\n\nSitemap: https://{}/sitemap.xml\n",
            d.host
        ),
        None => format!(
            "User-agent: *\nAllow: /\nDisallow: /login\nDisallow: /register\nDisallow: /profile\nDisallow: /home\nDisallow: /forgot-password\nDisallow: /reset-password\nDisallow: /api/\nDisallow: /*/edit/*\n\nSitemap: {}/sitemap.xml\n",
            s.cfg.base_url.trim_end_matches('/')
        ),
    };
    text_resp(body, 86400)
}

#[cfg(test)]
mod tests {
    use super::super::testsupport;
    use super::*;
    use ntex::http::StatusCode;

    #[test]
    fn rfc1123z_known_date() {
        // 2026-12-04 was a Friday.
        assert_eq!(
            rfc1123z("2026-12-04 08:00:00"),
            "Fri, 04 Dec 2026 08:00:00 +0000"
        );
        assert_eq!(ymd("2026-12-04 08:00:00"), "2026-12-04");
        assert_eq!(esc("<a>&\"'"), "&lt;a&gt;&amp;&quot;&apos;");
    }

    #[ntex::test]
    async fn seo_pages_render() {
        let mut t = testsupport::T::login("seo@t.id").await;
        for (uri, ct, needle) in [
            ("/sitemap.xml", "application/xml", "<urlset"),
            ("/rss.xml", "application/xml", "<rss version"),
            ("/robots.txt", "text/plain", "Sitemap:"),
        ] {
            let (s, h, b) = t.get_full(uri).await;
            assert_eq!(s, StatusCode::OK, "{uri}");
            assert!(
                h.get("content-type")
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .contains(ct),
                "{uri}"
            );
            assert!(b.contains(needle), "{uri}: {b}");
            assert_eq!(
                h.get("cache-control").unwrap(),
                if uri == "/robots.txt" {
                    "public, max-age=86400"
                } else {
                    "public, max-age=3600"
                }
            );
        }
        // domain-scoped via Host header, unknown slug 404s outside feed
        let (s, _, b) = t.get_host("/sitemap.xml", "unknown.example.com").await;
        assert!(
            s == StatusCode::NOT_FOUND && b.contains("Unknown domain"),
            "{b}"
        );
        // visible public post appears in feed
        let (s, _, _) = t
            .post_json(
                "/publish",
                "{\"content\":\"# Hi\\n\\nbody\",\"slug\":\"seo-post\",\"format\":\"markdown\"}",
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, b) = t.get("/sitemap.xml").await;
        assert!(s == StatusCode::OK && b.contains("seo-post"), "{b}");
        let (s, b) = t.get("/rss.xml").await;
        assert!(s == StatusCode::OK && b.contains("seo-post"), "{b}");
    }
}
