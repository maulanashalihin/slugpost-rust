//! Custom domains (dulak pattern). Hosts are stored normalized
//! (lowercase, trimmed); "slugpost.com" collapses to "" (main app)
//! for publish-flow helpers. The gate uses [`normalize_host`] (v2-style:
//! lowercase, keep :port as part of the identity).

use rusqlite::{params, Connection, OptionalExtension};

pub struct DomainRow {
    // Normalized host; read by homepage/domain flows (custom-domain phase).
    #[allow(dead_code)]
    pub host: String,
    pub user_id: i64,
    pub homepage_post_id: Option<String>,
    pub homepage_slug: String,
    pub verified_at: String,
}

pub struct PendingRow {
    pub host: String,
    pub user_id: i64,
    pub token_hash: String,
    /// Raw verify token (shown in the setup UI; edit-token precedent).
    pub token: String,
    pub expires_at: i64,
}

fn map_row(r: &rusqlite::Row) -> rusqlite::Result<DomainRow> {
    Ok(DomainRow {
        host: r.get(0)?,
        user_id: r.get(1)?,
        homepage_post_id: r.get(2)?,
        homepage_slug: r.get(3)?,
        verified_at: r.get(4)?,
    })
}

fn map_pending(r: &rusqlite::Row) -> rusqlite::Result<PendingRow> {
    Ok(PendingRow {
        host: r.get(0)?,
        user_id: r.get(1)?,
        token_hash: r.get(2)?,
        token: r.get(3)?,
        expires_at: r.get(4)?,
    })
}

/// Normalize a host the same way for reads and writes.
pub fn normalize(host: &str) -> String {
    let h = host.trim().to_lowercase();
    if h == "slugpost.com" || h == "www.slugpost.com" {
        String::new()
    } else {
        h
    }
}

/// v2-style host normalization: lowercase, trim, strip trailing dot.
/// The :port suffix (if any) is part of the identity. Never collapses
/// to "" — used by the gate and domain management.
pub fn normalize_host(host: &str) -> String {
    host.trim().to_lowercase().trim_end_matches('.').to_string()
}

/// v2 `validateDomainHost`: plausible DNS hostname, optional :port.
pub fn validate_host(host: &str) -> Result<(), String> {
    let host = normalize_host(host);
    if host.is_empty() {
        return Err("domain is required".into());
    }
    let mut hostname = host.as_str();
    if let Some(i) = host.find(':') {
        hostname = &host[..i];
        let port = &host[i + 1..];
        if port.is_empty() {
            return Err("port must not be empty".into());
        }
        match port.parse::<u32>() {
            Ok(p) if (1..=65535).contains(&p) && !port.contains(':') => {}
            _ => return Err("invalid port (must be 1-65535)".into()),
        }
    }
    if hostname.len() > 253 {
        return Err("domain too long".into());
    }
    if hostname.contains('/') {
        return Err("domain must not include scheme or path".into());
    }
    for label in hostname.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("invalid domain label".into());
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err("domain label must not start or end with hyphen".into());
        }
        if !label
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err("invalid character in domain".to_string());
        }
    }
    Ok(())
}

pub fn by_host(conn: &Connection, host: &str) -> rusqlite::Result<Option<DomainRow>> {
    conn.query_row(
        "SELECT host, user_id, homepage_post_id, homepage_slug, verified_at FROM domains WHERE host=?",
        params![host],
        map_row,
    )
    .optional()
}

/// Verified hosts owned by a user (for the publish dropdown).
pub fn list_hosts_by_user(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT host FROM domains WHERE user_id=? ORDER BY host")?;
    let rows = stmt.query_map(params![user_id], |r| r.get(0))?;
    rows.collect()
}

/// Verified domains with homepage info, for the /domains cards.
pub fn list_verified_by_user(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<DomainRow>> {
    let mut stmt = conn.prepare(
        "SELECT host, user_id, homepage_post_id, homepage_slug, verified_at FROM domains WHERE user_id=? ORDER BY host",
    )?;
    let rows = stmt.query_map(params![user_id], map_row)?;
    rows.collect()
}

#[allow(dead_code)]
pub fn create(conn: &Connection, host: &str, user_id: i64) -> rusqlite::Result<()> {
    super::exec_cached(
        conn,
        "INSERT INTO domains(host, user_id) VALUES(?,?)",
        params![normalize(host), user_id],
    )?;
    Ok(())
}

/// Create a pending verification. Caller must pre-check verified/pending
/// collisions (unique constraints are the backstop).
pub fn create_pending(
    conn: &Connection,
    host: &str,
    user_id: i64,
    token_hash: &str,
    token: &str,
    expires_at: i64,
) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "INSERT INTO pending_domains(host, user_id, token_hash, token, expires_at) VALUES(?,?,?,?,?)",
        params![host, user_id, token_hash, token, expires_at],
    )?;
    Ok(())
}

pub fn pending_by_host(conn: &Connection, host: &str) -> rusqlite::Result<Option<PendingRow>> {
    conn.query_row(
        "SELECT host, user_id, token_hash, token, expires_at FROM pending_domains WHERE host=?",
        params![host],
        map_pending,
    )
    .optional()
}

pub fn pending_by_user(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<PendingRow>> {
    let mut stmt = conn.prepare(
        "SELECT host, user_id, token_hash, token, expires_at FROM pending_domains WHERE user_id=? ORDER BY host",
    )?;
    let rows = stmt.query_map(params![user_id], map_pending)?;
    rows.collect()
}

/// Promote a pending record to verified (transaction). Returns host.
pub fn promote_pending(conn: &mut Connection, host: &str) -> rusqlite::Result<()> {
    let tx = conn.savepoint()?;
    let uid: i64 = tx.query_row(
        "SELECT user_id FROM pending_domains WHERE host=?",
        params![host],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO domains(host, user_id) VALUES(?,?)",
        params![host, uid],
    )?;
    tx.execute("DELETE FROM pending_domains WHERE host=?", params![host])?;
    tx.commit()
}

pub fn cancel_pending(conn: &Connection, host: &str, user_id: i64) -> rusqlite::Result<usize> {
    super::exec_cached(
        conn,
        "DELETE FROM pending_domains WHERE host=? AND user_id=?",
        params![host, user_id],
    )
}

pub fn remove_domain(conn: &Connection, host: &str, user_id: i64) -> rusqlite::Result<usize> {
    super::exec_cached(
        conn,
        "DELETE FROM domains WHERE host=? AND user_id=?",
        params![host, user_id],
    )
}

pub fn set_homepage(
    conn: &Connection,
    host: &str,
    post_id: Option<&str>,
    slug: &str,
) -> rusqlite::Result<()> {
    super::exec_cached(
        conn,
        "UPDATE domains SET homepage_post_id=?, homepage_slug=? WHERE host=?",
        params![post_id, slug, host],
    )?;
    Ok(())
}

/// Delete expired pending verifications. Returns rows removed.
pub fn purge_expired(conn: &Connection) -> rusqlite::Result<u64> {
    let n = super::exec_cached(
        conn,
        "DELETE FROM pending_domains WHERE expires_at < strftime('%s','now')",
        params![],
    )? as u64;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::test_pool;

    #[test]
    fn normalize_and_crud() {
        assert_eq!(normalize(" Blog.EXAMPLE.com "), "blog.example.com");
        assert_eq!(normalize("slugpost.com"), "");
        assert_eq!(normalize(""), "");
        assert_eq!(normalize_host(" Blog.EXAMPLE.com. "), "blog.example.com");
        assert!(validate_host("blog.example.com").is_ok());
        assert!(validate_host("blog.example.com:8080").is_ok());
        assert!(validate_host("").is_err());
        assert!(validate_host("http://x.com").is_err());
        assert!(validate_host("-bad.com").is_err());
        assert!(validate_host("a:99999").is_err());
        let (_pool, c) = test_pool();
        let uid = crate::db::users::create(&c, "a@t.id", "", "h").unwrap();
        assert!(list_hosts_by_user(&c, uid).unwrap().is_empty());
        create(&c, "Blog.Example.com", uid).unwrap();
        assert_eq!(
            list_hosts_by_user(&c, uid).unwrap(),
            vec!["blog.example.com"]
        );
        let d = by_host(&c, "blog.example.com").unwrap().unwrap();
        assert_eq!(d.host, "blog.example.com");
        assert_eq!(d.user_id, uid);
        assert!(d.homepage_post_id.is_none());
        assert!(d.homepage_slug.is_empty());
        assert!(by_host(&c, "nope.com").unwrap().is_none());
        assert!(create(&c, "blog.example.com", uid).is_err());
    }

    #[test]
    fn pending_lifecycle() {
        let (_pool, mut c) = test_pool();
        let uid = crate::db::users::create(&c, "p@t.id", "", "h").unwrap();
        create_pending(&c, "x.example.com", uid, "hash1", "tok1", 9999999999).unwrap();
        let p = pending_by_host(&c, "x.example.com").unwrap().unwrap();
        assert_eq!(p.token, "tok1");
        assert_eq!(pending_by_user(&c, uid).unwrap().len(), 1);
        promote_pending(&mut c, "x.example.com").unwrap();
        assert!(pending_by_host(&c, "x.example.com").unwrap().is_none());
        assert!(by_host(&c, "x.example.com").unwrap().is_some());
        crate::db::posts::create(
            &c,
            &crate::db::posts::NewPost {
                id: "01ABC".into(),
                slug: "hello".into(),
                domain: "x.example.com".into(),
                content: "hi".into(),
                title: "Hi".into(),
                format: "markdown".into(),
                edit_token_hash: "h".into(),
                edit_token: "t".into(),
                author_id: Some(uid),
                status: "published".into(),
                scheduled_at: None,
                expires_at: None,
                builder_doc: String::new(),
                builder_fonts: String::new(),
                description: String::new(),
                visibility: "public".into(),
            },
        )
        .unwrap();
        set_homepage(&c, "x.example.com", Some("01ABC"), "hello").unwrap();
        let d = by_host(&c, "x.example.com").unwrap().unwrap();
        assert_eq!(d.homepage_post_id.as_deref(), Some("01ABC"));
        assert_eq!(remove_domain(&c, "x.example.com", uid).unwrap(), 1);
        assert!(by_host(&c, "x.example.com").unwrap().is_none());
    }

    #[test]
    fn cancel_and_purge() {
        let (_pool, c) = test_pool();
        let uid = crate::db::users::create(&c, "c@t.id", "", "h").unwrap();
        create_pending(&c, "old.example.com", uid, "h1", "t1", 1).unwrap();
        create_pending(&c, "new.example.com", uid, "h2", "t2", 9999999999).unwrap();
        assert_eq!(cancel_pending(&c, "new.example.com", uid).unwrap(), 1);
        assert_eq!(purge_expired(&c).unwrap(), 1);
        assert!(pending_by_host(&c, "old.example.com").unwrap().is_none());
    }
}
