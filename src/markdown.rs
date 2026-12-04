//! Markdown rendering (Goldmark parity for the slugpost port).
//!
//! Matches the v2 Goldmark config: GFM (tables, strikethrough, task
//! lists), bare-URL linkify, smart punctuation (typographer), YAML
//! front-matter (parsed, never rendered), auto heading IDs, and escaped
//! raw HTML (XSS prevention — `html: false` equivalent).
//!
//! Code fences get classed syntax highlighting (syntect scopes as CSS
//! classes, light + dark styles live in the post view template), the
//! same shape as v2's chroma `WithClasses` output.
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

use comrak::adapters::{SyntaxHighlightMeta, SyntaxHighlighterAdapter};
use syntect::html::{ClassStyle, ClassedHTMLGenerator};
use syntect::parsing::SyntaxSet;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static ADAPTER: LazyLock<ClassedAdapter> = LazyLock::new(|| ClassedAdapter);

/// syntect scope classes (`<span class="keyword control">…`), styled by the
/// post view template. Unknown languages fall back to plain text.
struct ClassedAdapter;

impl SyntaxHighlighterAdapter for ClassedAdapter {
    fn write_highlighted(&self, output: &mut dyn fmt::Write, hl: &SyntaxHighlightMeta<'_>) -> fmt::Result {
        let syntax = SYNTAXES
            .find_syntax_by_token(hl.lang)
            .unwrap_or_else(|| SYNTAXES.find_syntax_plain_text());
        let mut gen = ClassedHTMLGenerator::new_with_class_style(
            syntax,
            &SYNTAXES,
            ClassStyle::SpacedPrefixed { prefix: "tok-" },
        );
        for line in hl.code.split_inclusive('\n') {
            gen.parse_html_for_line_which_includes_newline(line)
                .map_err(|_| fmt::Error)?;
        }
        output.write_str(&gen.finalize())
    }

    fn write_pre_tag(
        &self,
        output: &mut dyn fmt::Write,
        _hl: &SyntaxHighlightMeta<'_>,
        _attrs: BTreeMap<&str, Cow<'_, str>>,
    ) -> fmt::Result {
        output.write_str("<pre class=\"hlcode\">")
    }

    fn write_code_tag(
        &self,
        output: &mut dyn fmt::Write,
        hl: &SyntaxHighlightMeta<'_>,
        _attrs: BTreeMap<&str, Cow<'_, str>>,
    ) -> fmt::Result {
        // Keep the language as an ASCII token only (attribute-injection safe).
        let lang: String = hl.lang.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '+').collect();
        if lang.is_empty() {
            output.write_str("<code>")
        } else {
            write!(output, "<code class=\"language-{lang}\">")
        }
    }
}

fn options() -> comrak::Options<'static> {
    let mut o = comrak::Options::default();
    o.extension.strikethrough = true;
    o.extension.table = true;
    o.extension.tasklist = true;
    o.extension.autolink = true;
    o.extension.header_id_prefix = Some(String::new());
    o.extension.front_matter_delimiter = Some("---".to_owned());
    o.parse.smart = true;
    // Raw HTML is escaped, never passed through (v2 `html: false`).
    o.render.escape = true;
    o
}

/// Render markdown source to HTML.
pub fn render(content: &str) -> String {
    let o = options();
    let mut plugins = comrak::options::Plugins::default();
    plugins.render.codefence_syntax_highlighter = Some(&*ADAPTER);
    comrak::markdown_to_html_with_plugins(content, &o, &plugins)
}

/// First `# Title` (markdown) or first `<h1>` (HTML). Empty when none.
pub fn extract_title(content: &str, format: &str) -> String {
    if format.eq_ignore_ascii_case("html") {
        return extract_html_h1(content);
    }
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix('#') {
            if rest.starts_with([' ', '\t']) {
                let t = rest.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    String::new()
}

fn find_insensitive_from(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let hb = hay.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || from >= hb.len() {
        return None;
    }
    hb[from..]
        .windows(nb.len())
        .position(|w| w.eq_ignore_ascii_case(nb))
        .map(|p| from + p)
}

fn extract_html_h1(content: &str) -> String {
    let Some(start) = find_insensitive_from(content, "<h1", 0) else { return String::new() };
    let Some(rel_end) = content.as_bytes()[start..].iter().position(|&b| b == b'>') else {
        return String::new();
    };
    let body = start + rel_end + 1;
    if body > content.len() {
        return String::new();
    }
    let Some(end) = find_insensitive_from(content, "</h1>", body) else { return String::new() };
    // ASCII delimiters only: byte indices are always char boundaries.
    debug_assert!(content.is_char_boundary(body) && content.is_char_boundary(end));
    strip_tags(&content[body..end]).trim().to_string()
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// URL slug: lowercase, drop non `[word space -]`, collapse separators.
pub fn slugify(text: &str) -> String {
    let lower = text.to_lowercase();
    let mut kept = String::with_capacity(lower.len());
    for c in lower.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c.is_whitespace() {
            kept.push(c);
        }
    }
    let mut out = String::with_capacity(kept.len());
    let mut sep = false;
    for c in kept.chars() {
        if c.is_whitespace() || c == '_' {
            if !sep && !out.is_empty() {
                out.push('-');
            }
            sep = true;
        } else {
            sep = false;
            out.push(c);
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    while out.starts_with('-') {
        out.remove(0);
    }
    out
}

/// Plain-text excerpt (mirrors v2 `MarkdownHelper.getPreview`).
pub fn preview(content: &str, length: usize) -> String {
    let len = if length == 0 { 200 } else { length };
    let s = strip_markdown(content);
    if s.chars().count() > len {
        let cut: String = s.chars().take(len).collect();
        format!("{cut}...")
    } else {
        s
    }
}

fn strip_markdown(content: &str) -> String {
    // Drop fenced code blocks first.
    let mut no_fence = String::with_capacity(content.len());
    let mut in_fence = false;
    for line in content.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            no_fence.push_str(line);
            no_fence.push('\n');
        }
    }
    let mut out = String::with_capacity(no_fence.len());
    for line in no_fence.lines() {
        let mut l = line.trim_start();
        // Headers, blockquotes, list markers.
        if let Some(rest) = l.strip_prefix(['#']) {
            let t = rest.trim_start_matches(['#', ' ']);
            l = t;
        }
        if let Some(rest) = l.strip_prefix('>') {
            l = rest.trim_start();
        }
        for marker in ["- ", "* ", "+ "] {
            if let Some(rest) = l.strip_prefix(marker) {
                l = rest;
                break;
            }
        }
        // Ordered list markers ("1. ").
        let mut digits = 0;
        for c in l.chars() {
            if c.is_ascii_digit() {
                digits += 1;
            } else {
                break;
            }
        }
        if digits > 0 && l[digits..].starts_with(". ") {
            l = l[digits + 2..].trim_start();
        }
        out.push_str(&strip_inline(l));
        out.push(' ');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_inline(s: &str) -> String {
    // `code` -> code, **bold** -> bold, *it* -> it, [t](u) -> t.
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '`' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '`' {
                j += 1;
            }
            out.extend(&chars[i + 1..j.min(chars.len())]);
            i = j + 1;
        } else if chars[i] == '[' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != ']' {
                j += 1;
            }
            out.extend(&chars[i + 1..j.min(chars.len())]);
            i = j + 1;
            if i < chars.len() && chars[i] == '(' {
                while i < chars.len() && chars[i] != ')' {
                    i += 1;
                }
                i += 1;
            }
        } else if chars[i] == '*' {
            let double = i + 1 < chars.len() && chars[i + 1] == '*';
            i += if double { 2 } else { 1 };
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Light token colors (GitHub-light family), scoped to `pre.hlcode`.
/// Inlined by the post view template and returned by `/api/preview`.
pub fn code_css_light() -> &'static str {
    ".hlcode .tok-comment{color:#59636e;font-style:italic}\n\
     .hlcode .tok-keyword,.hlcode .tok-storage{color:#cf222e}\n\
     .hlcode .tok-string{color:#0a3069}\n\
     .hlcode .tok-constant{color:#0550ae}\n\
     .hlcode .tok-function{color:#8250df}\n\
     .hlcode .tok-type{color:#953800}\n\
     .hlcode .tok-invalid{color:#82071e;text-decoration:underline}\n"
}

/// Dark token colors (GitHub-dark family), applied under
/// `html.dark` (see post_view).
pub fn code_css_dark() -> &'static str {
    ".hlcode .tok-comment{color:#8b949e;font-style:italic}\n\
     .hlcode .tok-keyword,.hlcode .tok-storage{color:#ff7b72}\n\
     .hlcode .tok-string{color:#a5d6ff}\n\
     .hlcode .tok-constant{color:#79c0ff}\n\
     .hlcode .tok-function{color:#d2a8ff}\n\
     .hlcode .tok-type{color:#ffa657}\n\
     .hlcode .tok-invalid{color:#ffa198;text-decoration:underline}\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_gfm_and_heading_ids() {
        let html = render("# Hi\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n~~gone~~ **bold**\n\n- [x] done\n");
        assert!(html.contains("<h1") && html.contains("id=\"hi\""), "{html}");
        assert!(html.contains("<table>"), "{html}");
        assert!(html.contains("<del>gone</del>") || html.contains("<s>gone</s>"), "{html}");
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        assert!(html.contains("checkbox"), "{html}");
    }

    #[test]
    fn raw_html_is_escaped() {
        let html = render("<script>alert(1)</script>");
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
    }

    #[test]
    fn front_matter_is_stripped() {
        let html = render("---\ntitle: x\n---\n\nBody text.");
        assert!(!html.contains("title: x"), "{html}");
        assert!(html.contains("Body text."), "{html}");
    }

    #[test]
    fn bare_urls_autolink() {
        let html = render("see https://example.com now");
        assert!(html.contains("<a href=\"https://example.com\""), "{html}");
    }

    #[test]
    fn code_fence_gets_classed_spans() {
        let html = render("```rust\nfn main() {}\n```\n");
        assert!(html.contains("<pre class=\"hlcode\">"), "{html}");
        assert!(html.contains("class=\"language-rust\""), "{html}");
        assert!(html.contains("<span class="), "{html}");
    }

    #[test]
    fn code_fence_unknown_lang_is_safe() {
        let html = render("```<img src=x>\ncode\n```\n");
        assert!(!html.contains("<img"), "{html}");
    }

    #[test]
    fn titles_and_slugs() {
        assert_eq!(extract_title("# Hello World\nbody", "markdown"), "Hello World");
        assert_eq!(extract_title("no title", "markdown"), "");
        assert_eq!(extract_title("<h1 class=\"x\">Hi <b>there</b></h1>", "html"), "Hi there");
        assert_eq!(extract_title("nope", "html"), "");
        assert_eq!(slugify("Hello, World!  Test_case"), "hello-world-test-case");
        assert_eq!(slugify("  --Hi--  "), "hi");
        assert_eq!(slugify(""), "");
    }

    #[test]
    fn preview_strips_and_truncates() {
        let p = preview("# Title\n\nSome **bold** and `code` plus [link](http://x).", 200);
        assert!(!p.contains('#') && !p.contains("**"), "{p}");
        assert!(p.contains("Title") && p.contains("bold"), "{p}");
        let p2 = preview("word ".repeat(100).as_str(), 20);
        assert!(p2.ends_with("...") && p2.chars().count() == 23, "{p2}");
        assert_eq!(preview("short", 0).len(), 5);
    }
}
