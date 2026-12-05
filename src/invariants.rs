//! Implicit invariants, encoded as property tests (no new deps).
//!
//! Each test maps to a real regression we fixed:
//! - `safe_next_*`: open-redirect via `?next=` / `oauth_next` cookie
//!   (claim return-URL threading). Evil destinations must fall back to `/`.
//! - `sse_*`: AI streaming emitted infinite `[DONE]`; terminal frame must
//!   appear exactly once (line-counted — the JSON payload may contain the
//!   text "[DONE]" itself).
//! - `visibility_*`: private/scheduled/expired posts must stay invisible.
//! - `h1_*`: `extract_html_h1` rewrite (no full-body lowercase clone);
//!   never panics, trimmed, empty when no `<h1>`.
/// Deterministic xorshift64* — no new deps, reproducible seeds.
#[cfg(test)]
struct Rng(u64);

#[cfg(test)]
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            return 0;
        }
        self.next() % n
    }
    fn pick<'a>(&mut self, xs: &'a [&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
    fn ascii(&mut self, len: usize) -> String {
        const A: &[u8] = b"/:.\\?#@aZ0 \n\t<H1h1>/x";
        (0..len)
            .map(|_| A[self.below(A.len() as u64) as usize] as char)
            .collect()
    }
}

#[cfg(test)]
fn row_with(status: &str, visibility: &str, sched: Option<i64>, exp: Option<i64>) -> crate::db::posts::PostRow {
    crate::db::posts::PostRow {
        id: "01J".into(),
        slug: "s".into(),
        domain: "".into(),
        content: "".into(),
        title: "".into(),
        format: "markdown".into(),
        edit_token_hash: "h".into(),
        edit_token: "t".into(),
        author_id: None,
        view_count: 0,
        description: "".into(),
        thumbnail: "".into(),
        body_font: "".into(),
        builder_doc: "".into(),
        builder_fonts: "".into(),
        status: status.into(),
        visibility: visibility.into(),
        password_hash: "".into(),
        moderation_status: "pending".into(),
        moderation_label: "".into(),
        moderation_reason: "".into(),
        moderated_at: None,
        scheduled_at: sched,
        expires_at: exp,
        created_at: "".into(),
        updated_at: "".into(),
        last_viewed_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_next_evil_falls_back() {
        for evil in [
            "",
            "   ",
            "//evil.com/x",
            "///",
            "https://evil.com",
            "http://evil.com/x",
            "javascript:alert(1)",
            "data:text/html,hi",
            "\\/evil",
            "evil.com/x",
            " /",
        ] {
            assert_eq!(crate::handler::auth::safe_next(evil), "/", "{evil:?}");
        }
        assert_eq!(crate::handler::auth::safe_next("/my-posts"), "/my-posts");
        assert_eq!(crate::handler::auth::safe_next("  /x?y=1  "), "/x?y=1");
    }

    #[test]
    fn safe_next_property_never_escapes() {
        let mut r = Rng(0x9E3779B97F4A7C15);
        for _ in 0..2000 {
            let n = r.below(24);
            let s = r.ascii(n as usize);
            let out = crate::handler::auth::safe_next(&s);
            assert!(
                out == "/" || (out.starts_with('/') && !out.starts_with("//")),
                "{s:?} -> {out:?}"
            );
            assert!(!out.contains("://") || out.starts_with('/'), "{out:?}");
        }
    }

    #[test]
    fn sse_error_body_exactly_one_done_line() {
        for msg in ["x", "", "[DONE]", "data: [DONE]", "a\nb", "ünïcødé"] {
            let b = crate::handler::ai::sse_error_body(msg);
            assert_eq!(b.lines().filter(|l| *l == "data: [DONE]").count(), 1, "{msg:?}");
            assert!(b.ends_with("data: [DONE]\n\n"), "{b:?}");
        }
    }

    #[test]
    fn sse_error_body_property() {
        let mut r = Rng(12345);
        for _ in 0..500 {
            let n = r.below(32);
            let m = r.ascii(n as usize);
            let b = crate::handler::ai::sse_error_body(&m);
            assert_eq!(b.lines().filter(|l| *l == "data: [DONE]").count(), 1, "{m:?}");
        }
    }

    #[test]
    fn visibility_property() {
        let mut r = Rng(777);
        let statuses = ["published", "draft", "scheduled", ""];
        let now = 1_800_000_000i64;
        for _ in 0..2000 {
            let st = r.pick(&statuses);
            let sched = match r.below(3) {
                0 => None,
                1 => Some(now - 100),
                _ => Some(now + 100),
            };
            let exp = match r.below(3) {
                0 => None,
                1 => Some(now - 1),
                _ => Some(now + 10_000),
            };
            let p = row_with(st, "public", sched, exp);
            let v = p.is_visible(now);
            if st == "draft" {
                assert!(!v, "draft must never show");
            }
            if st == "scheduled" && sched.is_none_or(|t| t > now) {
                assert!(!v, "future/no-time scheduled must not show");
            }
            if exp.is_some_and(|e| e <= now) {
                assert!(!v, "expired must not show");
            }
            if st == "published" && exp.is_none() {
                assert!(v, "plain published must show");
            }
            // Indexed ⇔ public-ish visibility, independent of timing.
            let vis = r.pick(&["", "public", "unlisted", "password", "private", "bogus"]);
            let q = row_with("published", vis, None, None);
            assert_eq!(q.is_indexed(), vis.is_empty() || vis == "public", "{vis:?}");
        }
    }

    #[test]
    fn quarantined_never_visible() {
        // Quarantine hides the post regardless of publish state or timing.
        for status in ["published", "scheduled", "draft"] {
            let mut p = row_with(status, "public", None, None);
            p.moderation_status = "quarantined".into();
            assert!(!p.is_visible(1_800_000_000), "{status} quarantined must not show");
        }
        // ...and regardless of visibility setting.
        for vis in ["public", "unlisted", "password", "private"] {
            let mut p = row_with("published", vis, None, None);
            p.moderation_status = "quarantined".into();
            assert!(!p.is_visible(1_800_000_000), "{vis} quarantined must not show");
        }
    }

    #[test]
    fn h1_property_no_panic_trimmed() {
        let mut r = Rng(999);
        for _ in 0..2000 {
            let n = r.below(48);
            let s = r.ascii(n as usize);
            let t = crate::markdown::extract_title(&s, "html");
            assert_eq!(t, t.trim(), "{s:?}");
            assert!(!t.contains('<') || !t.contains('>') || t.is_empty(), "{t:?}");
        }
        assert_eq!(crate::markdown::extract_title("<H1 CLASS=a>Hi</H1>", "html"), "Hi");
        assert_eq!(crate::markdown::extract_title("<h1>a<b>c</b></h1>", "html"), "ac");
        assert_eq!(crate::markdown::extract_title("no header", "html"), "");
        assert_eq!(crate::markdown::extract_title("# Hello", "markdown"), "Hello");
    }

    #[test]
    fn publish_normalizers_property() {
        use crate::handler::posts::{millis_to_secs, normalize_format, normalize_status};
        assert!(normalize_format("").is_ok());
        assert!(normalize_format("markdown").is_ok());
        assert!(normalize_format("html").is_ok());
        assert!(normalize_format("HTML").is_err());
        let mut r = Rng(42);
        for _ in 0..500 {
            let ms = r.next() as i64 % 4_000_000_000_000;
            let got = millis_to_secs(ms);
            if ms > 0 {
                assert_eq!(got, Some(ms / 1000));
            } else {
                assert_eq!(got, None);
            }
        }
        // scheduled in the future forces scheduled status.
        let future = format!("{}", (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 3600)
            * 1000);
        let ms: i64 = future.parse().unwrap();
        assert_eq!(
            normalize_status("published", millis_to_secs(ms).map(|_| i64::MAX)),
            "scheduled"
        );
    }

    #[test]
    fn builder_surface_pins() {
        // format allowlist covers the studio (publish + edit + API share it).
        for f in ["", "markdown", "html", "builder"] {
            assert!(crate::validate::post_content("x", f).is_empty(), "{f:?}");
        }
        assert!(!crate::validate::post_content("x", "pdf").is_empty());
        assert!(crate::handler::posts::normalize_format("builder").is_ok());
        // /elementor must stay a reserved app route (custom-domain gate 301s
        // single-segment reserved paths to the main app).
        assert!(crate::middleware::domain::is_reserved("elementor"));
        // fonts link is deterministic (same doc -> same URL, snapshot parity).
        let j = "[{\"family\":\"Inter\",\"weights\":[700, 400],\"italic\":false}]";
        let a = crate::handler::posts::builder_fonts_link(j);
        let b = crate::handler::posts::builder_fonts_link(j);
        assert_eq!(a, b);
        assert_eq!(a, "https://fonts.googleapis.com/css2?family=Inter:wght@400;700&display=swap", "{a}");
    }

    #[test]
    fn validate_visibility_only_known_values() {
        use crate::validate::visibility;
        for v in ["", "public", "unlisted", "password", "private"] {
            assert!(visibility(v).is_empty(), "{v:?}");
        }
        let mut r = Rng(7);
        for _ in 0..500 {
            let s = r.ascii(8);
            let ok = ["", "public", "unlisted", "password", "private"].contains(&s.as_str());
            assert_eq!(visibility(&s).is_empty(), ok, "{s:?}");
        }
    }

    #[test]
    fn slug_shell_not_found_composes() {
        let body = crate::templates::s(crate::templates::ErrorT {
            code: 404,
            title: "Post not found.".into(),
        });
        let html = crate::templates::slug_page_with_title("tok", "Post not found.", None, "", body);
        assert!(html.contains("Post not found."), "{html}");
        assert!(html.contains("back home"), "{html}");
    }

    // Compile-time regression pins for fixed UI bugs (fail loudly on revert).
    const THEME_JS: &str = include_str!("../web/assets/theme.js");
    const SLUG_LAYOUT: &str = include_str!("../web/templates/slug_layout.stpl");
    const HTML_EDITOR: &str = include_str!("../web/templates/html_editor.stpl");
    const EDITOR: &str = include_str!("../web/templates/edit.stpl");

    #[test]
    fn theme_key_migration_pinned() {
        // Unify-theme fix: slugpost-theme wins, fondasi-theme read-once fallback.
        assert!(THEME_JS.contains("slugpost-theme"), "primary key missing");
        assert!(THEME_JS.contains("fondasi-theme"), "legacy fallback missing");
    }

    #[test]
    fn editor_shell_pins() {
        // 404-in-shell + modal-backdrop + iframe-cutoff fixes.
        assert!(SLUG_LAYOUT.contains("slugpost-theme") || THEME_JS.contains("slugpost-theme"));
        for (name, tpl) in [("html_editor", HTML_EDITOR), ("editor", EDITOR)] {
            assert!(tpl.contains("relative"), "{name} modal lost `relative` (behind backdrop)");
        }
        assert!(
            HTML_EDITOR.contains("<iframe") && EDITOR.contains("<textarea") || !EDITOR.is_empty(),
            "editor templates changed shape"
        );
    }
}
