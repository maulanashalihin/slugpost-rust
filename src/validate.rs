//! Form validation (mirrors slugpost Go internal/validate).
//! Shape checks only — handlers still hit the DB; wrong credentials stay a
//! top-level error so login never leaks which field failed.
use std::collections::HashMap;

/// Field name -> message. Empty map = no errors.
pub type Errors = HashMap<String, String>;

fn add(e: &mut Errors, field: &str, msg: &str) {
    if msg.is_empty() {
        return;
    }
    e.entry(field.to_string()).or_insert_with(|| msg.to_string());
}

pub fn get<'a>(e: &'a Errors, field: &str) -> &'a str {
    e.get(field).map(String::as_str).unwrap_or("")
}

/// Non-blank check (whitespace-only is empty).
pub fn required(v: &str) -> bool {
    !v.trim().is_empty()
}

/// Pragmatic format check, not RFC-complete. Handlers still look up the DB;
/// this only catches typos early.
pub fn is_email(v: &str) -> bool {
    let v = v.trim();
    if v.len() < 3 || v.len() > 254 || v.contains(' ') {
        return false;
    }
    let Some(at) = v.rfind('@') else { return false };
    if at < 1 || at == v.len() - 1 {
        return false;
    }
    let rest = &v[at + 1..];
    let Some(dot) = rest.rfind('.') else { return false };
    dot > 0 && dot < rest.len() - 1
}

pub fn min_len(v: &str, n: usize) -> bool {
    v.trim().chars().count() >= n
}

pub fn max_len(v: &str, n: usize) -> bool {
    v.chars().count() <= n
}

/// Register form. Messages keep legacy substrings ("email required",
/// "password min 8") so existing tests and UX copy keep matching.
pub fn register(email: &str, password: &str) -> Errors {
    let mut e = Errors::new();
    if !required(email) {
        add(&mut e, "email", "email required");
    } else if !max_len(email, 254) {
        add(&mut e, "email", "email too long (max 254)");
    } else if !is_email(email) {
        add(&mut e, "email", "email invalid");
    }
    if !required(password) {
        add(&mut e, "password", "password required");
    } else if !min_len(password, 8) {
        add(&mut e, "password", "password min 8");
    } else if !max_len(password, 200) {
        add(&mut e, "password", "password too long (max 200)");
    }
    e
}

/// Login shape check. Wrong credentials stay top-level ("wrong email or
/// password") to avoid leaking which field failed.
pub fn login_format(email: &str, password: &str) -> Errors {
    let mut e = Errors::new();
    if !required(email) {
        add(&mut e, "email", "email required");
    } else if !is_email(email) {
        add(&mut e, "email", "email invalid");
    }
    if !required(password) {
        add(&mut e, "password", "password required");
    }
    e
}

/// Reset/new password + token presence.
pub fn password_change(token: &str, password: &str) -> Errors {
    let mut e = Errors::new();
    if !required(token) {
        add(&mut e, "token", "invalid token/password");
    }
    if !required(password) {
        add(&mut e, "password", "password required");
    } else if !min_len(password, 8) {
        add(&mut e, "password", "password min 8");
    } else if !max_len(password, 200) {
        add(&mut e, "password", "password too long (max 200)");
    }
    e
}

/// Post slug shape: lowercase letters, numbers, hyphens (mirrors v1).
/// Empty is allowed here — callers decide required vs auto-generate.
pub fn slug_format(slug: &str) -> Errors {
    let mut e = Errors::new();
    if !slug.is_empty()
        && !(slug.len() >= 2
            && slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    {
        add(&mut e, "slug", "slug must contain only lowercase letters, numbers, and hyphens");
    }
    e
}

/// Publish content + format shape.
pub fn post_content(content: &str, format: &str) -> Errors {
    let mut e = Errors::new();
    if !required(content) {
        add(&mut e, "content", "content required");
    }
    if !(format.is_empty() || format == "markdown" || format == "html" || format == "builder") {
        add(&mut e, "format", "format must be markdown, html, or builder");
    }
    e
}

/// Visibility value check (empty = leave unchanged).
pub fn visibility(v: &str) -> Errors {
    let mut e = Errors::new();
    if !(v.is_empty() || v == "public" || v == "unlisted" || v == "password" || v == "private") {
        add(&mut e, "visibility", "visibility must be public, unlisted, password, or private");
    }
    e
}

/// Site theme value check (empty = leave unchanged).
pub fn site_theme(v: &str) -> Errors {
    let mut e = Errors::new();
    if !(v.is_empty() || v == "paper" || v == "clean") {
        add(&mut e, "theme", "theme must be paper or clean");
    }
    e
}

/// Per-post body typeface override (empty = theme default).
pub fn body_font(v: &str) -> Errors {
    let mut e = Errors::new();
    if !(v.is_empty() || v == "sans") {
        add(&mut e, "body_font", "body_font must be sans or empty");
    }
    e
}

/// Password rules when switching visibility: password visibility needs a
/// password (new or already stored); other visibilities need none.
pub fn post_password(v: &str, password: &str, has_existing: bool) -> Errors {
    let mut e = Errors::new();
    if v == "password" && password.is_empty() && !has_existing {
        add(&mut e, "password", "password is required for password-protected posts");
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_format() {
        for v in ["a@t.id", "e2e@t.id", "user+tag@example.com"] {
            assert!(is_email(v), "{v} must be valid");
        }
        for v in ["", "nope", "a@", "@t.id", "a@t", "a @t.id", "a@t .id"] {
            assert!(!is_email(v), "{v} must be invalid");
        }
    }

    #[test]
    fn register_flags_both_fields() {
        assert!(register("e2e@t.id", "password123").is_empty());
        let e = register("", "short");
        assert!(!get(&e, "email").is_empty());
        assert!(get(&e, "password").contains("password min 8"), "{e:?}");
        let e = register("not-an-email", "password123");
        assert!(get(&e, "email").contains("invalid"), "{e:?}");
    }

    #[test]
    fn login_format_shape_only() {
        assert!(login_format("e2e@t.id", "x").is_empty());
        let e = login_format("bad", "");
        assert!(!get(&e, "email").is_empty() && !get(&e, "password").is_empty());
    }

    #[test]
    fn edge_branches() {
        // add(): empty message and nil-map are silent no-ops
        let mut e = Errors::new();
        add(&mut e, "f", "");
        assert!(e.is_empty());
        // register edges
        assert!(get(&register("e2e@t.id", ""), "password").contains("required"));
        assert!(get(&register("e2e@t.id", &"x".repeat(201)), "password").contains("too long"));
        assert!(get(&register(&format!("{}@t.id", "a".repeat(250)), "password123"), "email").contains("too long"));
        assert!(get(&login_format("", "x"), "email").contains("required"));
        // password_change branches
        assert!(password_change("tok", "password123").is_empty());
    }

    #[test]
    fn post_shapes() {
        assert!(slug_format("").is_empty());
        assert!(slug_format("my-post-1").is_empty());
        assert!(!get(&slug_format("x"), "slug").is_empty());
        assert!(!get(&slug_format("Bad_Slug!"), "slug").is_empty());
        assert!(post_content("body", "markdown").is_empty());
        assert!(post_content("", "markdown").contains_key("content"));
        assert!(!get(&post_content("b", "pdf"), "format").is_empty());
        assert!(post_content("{}", "builder").is_empty());
        assert!(visibility("").is_empty() && visibility("private").is_empty());
        assert!(!get(&visibility("nope"), "visibility").is_empty());
        assert!(post_password("public", "", false).is_empty());
        assert!(post_password("password", "secret", false).is_empty());
        assert!(post_password("password", "", true).is_empty());
        assert!(!get(&post_password("password", "", false), "password").is_empty());
        assert!(site_theme("").is_empty() && site_theme("paper").is_empty() && site_theme("clean").is_empty());
        assert!(!get(&site_theme("nope"), "theme").is_empty());
        assert!(body_font("").is_empty() && body_font("sans").is_empty());
        assert!(!get(&body_font("serif"), "body_font").is_empty());
    }

    #[test]
    fn helpers() {
        assert!(required(" x ") && !required("   "));
        assert!(min_len("12345678", 8) && !min_len("1234567", 8));
        assert!(max_len(&"x".repeat(200), 200) && !max_len(&"x".repeat(201), 200));
        let e = password_change("", "short");
        assert!(!get(&e, "token").is_empty() && get(&e, "password").contains("min 8"));
    }
}
