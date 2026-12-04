//! Custom domains (dulak pattern). Hosts are stored normalized
//! (lowercase, trimmed); "slugpost.com" collapses to "" (main app).

use rusqlite::{Connection, OptionalExtension, params};

pub struct DomainRow {
    // Normalized host; read by homepage/domain flows (custom-domain phase).
    #[allow(dead_code)]
    pub host: String,
    pub user_id: i64,
    // Wired in the custom-domain phase (homepage picker); mapped to keep the row complete.
    #[allow(dead_code)]
    pub homepage_post_id: Option<String>,
    // Wired in the custom-domain phase (homepage picker); mapped to keep the row complete.
    #[allow(dead_code)]
    pub homepage_slug: String,
}

fn map_row(r: &rusqlite::Row) -> rusqlite::Result<DomainRow> {
    Ok(DomainRow { host: r.get(0)?, user_id: r.get(1)?, homepage_post_id: r.get(2)?, homepage_slug: r.get(3)? })
}

/// Normalize a host the same way for reads and writes.
pub fn normalize(host: &str) -> String {
    let h = host.trim().to_lowercase();
    if h == "slugpost.com" || h == "www.slugpost.com" { String::new() } else { h }
}

pub fn by_host(conn: &Connection, host: &str) -> rusqlite::Result<Option<DomainRow>> {
    conn.query_row(
        "SELECT host, user_id, homepage_post_id, homepage_slug FROM domains WHERE host=?",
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

// Wired in the custom-domain phase (handlers call by_host/list_hosts_by_user so far).
#[allow(dead_code)]
pub fn create(conn: &Connection, host: &str, user_id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO domains(host, user_id) VALUES(?,?)",
        params![normalize(host), user_id],
    )?;
    Ok(())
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
        let (_pool, c) = test_pool();
        let uid = crate::db::users::create(&c, "a@t.id", "", "h").unwrap();
        assert!(list_hosts_by_user(&c, uid).unwrap().is_empty());
        create(&c, "Blog.Example.com", uid).unwrap();
        assert_eq!(list_hosts_by_user(&c, uid).unwrap(), vec!["blog.example.com"]);
        let d = by_host(&c, "blog.example.com").unwrap().unwrap();
        assert_eq!(d.host, "blog.example.com");
        assert_eq!(d.user_id, uid);
        assert!(d.homepage_post_id.is_none());
        assert!(d.homepage_slug.is_empty());
        assert!(by_host(&c, "nope.com").unwrap().is_none());
        assert!(create(&c, "blog.example.com", uid).is_err());
    }
}
