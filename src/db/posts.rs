//! Posts (slugpost core). Dulak pattern: one typed function per query.
//!
//! Slug namespace is per-domain: UNIQUE(slug, domain) with '' = main app.
//! IDs and edit tokens are TEXT (ULIDs / hex); tokens are stored hashed.

use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone)]
pub struct PostRow {
    pub id: String,
    pub slug: String,
    pub domain: String,
    pub content: String,
    pub title: String,
    pub format: String,
    // Lookup key; compared in SQL, read back only in tests.
    #[allow(dead_code)]
    pub edit_token_hash: String,
    /// Raw bearer token — only ever shown to the post owner (my-posts,
    /// publish response). Never in public API shapes.
    pub edit_token: String,
    pub author_id: Option<i64>,
    pub view_count: i64,
    pub description: String,
    pub thumbnail: String,
    /// Body typeface override: "" = theme default (serif), "sans" = sans.
    pub body_font: String,
    /// Editable builder source (DocState JSON). "" = not a builder post.
    /// `content` holds the rendered snapshot HTML for format='builder'.
    pub builder_doc: String,
    /// renderStatic font needs JSON ([{family, weights[], italic}]).
    pub builder_fonts: String,
    pub status: String,
    pub visibility: String,
    pub password_hash: String,
    // Wired in the moderation phase (list_pending/verify).
    #[allow(dead_code)]
    pub moderation_status: String,
    /// AI reviewer verdict (00020): abuse category + one-line English
    /// reason + review time. '' = never reviewed.
    pub moderation_label: String,
    pub moderation_reason: String,
    // Read back in tests + future admin surfacing (verdict timing).
    #[allow(dead_code)]
    pub moderated_at: Option<i64>,
    pub scheduled_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    // Analytics surface (my-posts shows relative updated_at instead).
    #[allow(dead_code)]
    pub last_viewed_at: Option<String>,
}

fn map_row(r: &rusqlite::Row) -> rusqlite::Result<PostRow> {
    Ok(PostRow {
        id: r.get(0)?,
        slug: r.get(1)?,
        domain: r.get(2)?,
        content: r.get(3)?,
        title: r.get(4)?,
        format: r.get(5)?,
        edit_token_hash: r.get(6)?,
        edit_token: r.get(7)?,
        author_id: r.get(8)?,
        view_count: r.get(9)?,
        description: r.get(10)?,
        thumbnail: r.get(11)?,
        body_font: r.get(21).unwrap_or_default(),
        builder_doc: r.get(22).unwrap_or_default(),
        builder_fonts: r.get(23).unwrap_or_default(),
        status: r.get(12)?,
        visibility: r.get(13)?,
        password_hash: r.get(14)?,
        moderation_status: r.get(15)?,
        moderation_label: r.get(24).unwrap_or_default(),
        moderation_reason: r.get(25).unwrap_or_default(),
        moderated_at: r.get(26).unwrap_or(None),
        scheduled_at: r.get(16)?,
        expires_at: r.get(17)?,
        created_at: r.get(18)?,
        updated_at: r.get(19)?,
        last_viewed_at: r.get(20)?,
    })
}

const COLS: &str = "id, slug, domain, content, title, format, edit_token_hash, edit_token, author_id, view_count, description, thumbnail, status, visibility, password_hash, moderation_status, scheduled_at, expires_at, created_at, updated_at, last_viewed_at, body_font, builder_doc, builder_fonts, moderation_label, moderation_reason, moderated_at";

impl PostRow {
    /// Visible to anonymous visitors at `now` (epoch seconds).
    /// Quarantined posts are invisible everywhere (public view, feeds,
    /// view beacon) — only an admin can restore them.
    pub fn is_visible(&self, now: i64) -> bool {
        if self.moderation_status == "quarantined" {
            return false;
        }
        if self.status == "draft" {
            return false;
        }
        if self.status == "scheduled" {
            match self.scheduled_at {
                Some(t) if t > now => return false,
                None => return false,
                _ => {}
            }
        }
        if let Some(exp) = self.expires_at {
            if exp <= now {
                return false;
            }
        }
        true
    }

    /// Appears in RSS/sitemap/search engines: public only.
    pub fn is_indexed(&self) -> bool {
        self.visibility.is_empty() || self.visibility == "public"
    }
}

pub struct NewPost {
    pub id: String,
    pub slug: String,
    pub domain: String,
    pub content: String,
    pub title: String,
    pub format: String,
    // Lookup key; compared in SQL, read back only in tests.
    #[allow(dead_code)]
    pub edit_token_hash: String,
    pub edit_token: String,
    pub author_id: Option<i64>,
    pub status: String,
    pub scheduled_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub builder_doc: String,
    pub builder_fonts: String,
    pub description: String,
    pub visibility: String,
}

pub fn create(conn: &Connection, p: &NewPost) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "INSERT INTO posts(id, slug, domain, content, title, format, edit_token_hash, edit_token, author_id, status, scheduled_at, expires_at, builder_doc, builder_fonts, description, visibility) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![p.id, p.slug, p.domain, p.content, p.title, p.format, p.edit_token_hash, p.edit_token, p.author_id, p.status, p.scheduled_at, p.expires_at, p.builder_doc, p.builder_fonts, p.description, p.visibility],
    )?;
    Ok(())
}
pub fn by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<PostRow>> {
    conn.query_row(&format!("SELECT {COLS} FROM posts WHERE id=?"), params![id], map_row).optional()
}

/// Any status (used by edit/settings/claim flows — token gates access).
pub fn by_slug(conn: &Connection, slug: &str, domain: &str) -> rusqlite::Result<Option<PostRow>> {
    conn.query_row(
        &format!("SELECT {COLS} FROM posts WHERE slug=? AND domain=?"),
        params![slug, domain],
        map_row,
    )
    .optional()
}

/// Global token lookup (edit links carry no domain); slug verified by caller.
pub fn by_token_hash(conn: &Connection, token_hash: &str) -> rusqlite::Result<Option<PostRow>> {
    conn.query_row(
        &format!("SELECT {COLS} FROM posts WHERE edit_token_hash=?"),
        params![token_hash],
        map_row,
    )
    .optional()
}

pub fn is_slug_taken(conn: &Connection, slug: &str, domain: &str) -> rusqlite::Result<bool> {
    let n: i64 =
        conn.query_row("SELECT COUNT(*) FROM posts WHERE slug=? AND domain=?", params![slug, domain], |r| r.get(0))?;
    Ok(n > 0)
}

/// Author's posts, newest first (ULIDs sort lexicographically).
pub fn list_by_author(conn: &Connection, author_id: i64) -> rusqlite::Result<Vec<PostRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM posts WHERE author_id=? ORDER BY id DESC"))?;
    let rows = stmt.query_map(params![author_id], map_row)?;
    rows.collect()
}

// Wired in the custom-domain phase (domain feeds).
#[allow(dead_code)]
pub fn list_by_domain(conn: &Connection, domain: &str) -> rusqlite::Result<Vec<PostRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM posts WHERE domain=? ORDER BY id DESC"))?;
    let rows = stmt.query_map(params![domain], map_row)?;
    rows.collect()
}

// Wired in the custom-domain phase (domain cards).
#[allow(dead_code)]
pub fn count_by_domain(conn: &Connection, domain: &str) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COUNT(*) FROM posts WHERE domain=?", params![domain], |r| r.get(0))
}

/// Currently-visible posts (published, due schedule, unexpired), any domain.
// Wired in the SEO phase (RSS/sitemap feeds).
#[allow(dead_code)]
pub fn all_visible(conn: &Connection, now: i64) -> rusqlite::Result<Vec<PostRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM posts WHERE status='published' AND moderation_status != 'quarantined' AND (expires_at IS NULL OR expires_at>? ) ORDER BY id DESC"
    ))?;
    let rows = stmt.query_map(params![now], map_row)?;
    rows.collect()
}

pub struct ContentUpdate<'a> {
    pub content: &'a str,
    pub title: &'a str,
    pub format: &'a str,
    pub slug: &'a str,
    pub status: &'a str,
    pub scheduled_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub builder_doc: &'a str,
    pub builder_fonts: &'a str,
}

pub fn update_content(conn: &Connection, id: &str, u: &ContentUpdate) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "UPDATE posts SET content=?, title=?, format=?, slug=?, status=?, scheduled_at=?, expires_at=?, builder_doc=?, builder_fonts=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        params![u.content, u.title, u.format, u.slug, u.status, u.scheduled_at, u.expires_at, u.builder_doc, u.builder_fonts, id],
    )?;
    Ok(())
}

/// Cheap autosave: refresh the editable builder source + page meta without
/// touching the published snapshot or the slug (URLs stay stable mid-edit;
/// renames happen explicitly at publish). Publish writes both via
/// update_content.
pub fn update_builder_doc(conn: &Connection, id: &str, doc: &str, title: &str, description: &str) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "UPDATE posts SET builder_doc=?, title=?, description=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        params![doc, title, description, id],
    )?;
    Ok(())
}

/// Immediate Address rename from the builder Page settings (OK = saved
/// now). Validation + collision are checked by the caller, like the
/// Settings page and the builder publish path.
pub fn update_slug(conn: &Connection, id: &str, slug: &str) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "UPDATE posts SET slug=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        params![slug, id],
    )?;
    Ok(())
}

pub struct SettingsUpdate<'a> {
    pub slug: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub thumbnail: &'a str,
    pub body_font: &'a str,
    pub visibility: &'a str,
    pub password_hash: &'a str,
}

pub fn update_settings(conn: &Connection, id: &str, u: &SettingsUpdate) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "UPDATE posts SET slug=?, title=?, description=?, thumbnail=?, body_font=?, visibility=?, password_hash=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        params![u.slug, u.title, u.description, u.thumbnail, u.body_font, u.visibility, u.password_hash, id],
    )?;
    Ok(())
}

/// Visibility-only update (builder indexable toggle). Password/private
/// transitions stay on the Settings page (they need password handling).
pub fn update_visibility(conn: &Connection, id: &str, visibility: &str) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "UPDATE posts SET visibility=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        params![visibility, id],
    )?;
    Ok(())
}

/// Visibility + description update (builder publish path; slug and password
/// handling stay in their dedicated flows).
pub fn update_settings_visibility_desc(conn: &Connection, id: &str, visibility: &str, description: &str) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "UPDATE posts SET visibility=?, description=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        params![visibility, description, id],
    )?;
    Ok(())
}

/// Claim an anonymous post. Only unclaimed posts move (rows==1 on success).
pub fn claim(conn: &Connection, id: &str, user_id: i64) -> rusqlite::Result<bool> {
    let n = super::exec_cached(conn, 
        "UPDATE posts SET author_id=?, updated_at=CURRENT_TIMESTAMP WHERE id=? AND author_id IS NULL",
        params![user_id, id],
    )?;
    Ok(n == 1)
}

// Wired in the moderation phase (ownership-free delete).
#[allow(dead_code)]
pub fn delete(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    super::exec_cached(conn, "DELETE FROM posts WHERE id=?", params![id])?;
    Ok(())
}

/// Author-guarded delete (API + dashboard). True when a row was removed.
pub fn delete_owned(conn: &Connection, id: &str, user_id: i64) -> rusqlite::Result<bool> {
    let n = super::exec_cached(conn, "DELETE FROM posts WHERE id=? AND author_id=?", params![id, user_id])?;
    Ok(n > 0)
}

pub fn increment_view(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "UPDATE posts SET view_count=view_count+1, last_viewed_at=CURRENT_TIMESTAMP WHERE id=?",
        params![id],
    )?;
    Ok(())
}

/// Move across slug namespaces (main <-> custom domain). Caller checks the
/// destination slug is free. Returns false on slug collision.
pub fn move_domain(conn: &Connection, id: &str, new_domain: &str) -> rusqlite::Result<bool> {
    let slug: Option<String> =
        conn.query_row("SELECT slug FROM posts WHERE id=?", params![id], |r| r.get(0)).optional()?;
    let Some(slug) = slug else { return Ok(false) };
    if is_slug_taken(conn, &slug, new_domain)? {
        return Ok(false);
    }
    super::exec_cached(conn, 
        "UPDATE posts SET domain=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        params![new_domain, id],
    )?;
    Ok(true)
}

/// Oldest pending-moderation posts first.
// Wired in the moderation phase (AI-agent review queue).
#[allow(dead_code)]
/// Full-corpus audit listing (newest first, capped).
pub fn list_all(conn: &Connection, limit: i64) -> rusqlite::Result<Vec<PostRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM posts ORDER BY id DESC LIMIT ?"))?;
    let rows = stmt.query_map(params![limit], map_row)?;
    rows.collect()
}

pub fn list_pending_moderation(conn: &Connection, limit: i64) -> rusqlite::Result<Vec<PostRow>> {
    let mut stmt =
        conn.prepare(&format!("SELECT {COLS} FROM posts WHERE moderation_status='pending' ORDER BY id ASC LIMIT ?"))?;
    let rows = stmt.query_map(params![limit], map_row)?;
    rows.collect()
}

// Wired in the moderation phase (AI-agent approvals).
#[allow(dead_code)]
pub fn verify(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    super::exec_cached(conn, "UPDATE posts SET moderation_status='verified' WHERE id=?", params![id])?;
    Ok(())
}

/// Admin review queue: pending first, then AI-held, then quarantined
/// (anonymous first — highest abuse risk — oldest first in each bucket).
pub fn list_review_queue(conn: &Connection, limit: i64) -> rusqlite::Result<Vec<PostRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM posts WHERE moderation_status IN ('pending','held','quarantined') \
         ORDER BY CASE WHEN moderation_status='pending' THEN 0 WHEN moderation_status='held' THEN 1 ELSE 2 END, \
         (author_id IS NULL) DESC, id ASC LIMIT ?"
    ))?;
    let rows = stmt.query_map(params![limit], map_row)?;
    rows.collect()
}

/// (pending, held, quarantined) counts for the admin dashboard.
pub fn count_by_moderation(conn: &Connection) -> rusqlite::Result<(i64, i64, i64)> {
    conn.query_row(
        "SELECT COALESCE(SUM(moderation_status='pending'),0), COALESCE(SUM(moderation_status='held'),0), COALESCE(SUM(moderation_status='quarantined'),0) FROM posts",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
}

/// Record the AI (or admin) verdict. `status` is 'verified' or
/// 'quarantined'. True when a row moved.
pub fn set_verdict(conn: &Connection, id: &str, status: &str, label: &str, reason: &str) -> rusqlite::Result<bool> {
    let n = super::exec_cached(conn, 
        "UPDATE posts SET moderation_status=?, moderation_label=?, moderation_reason=?, moderated_at=strftime('%s','now') WHERE id=?",
        params![status, label, reason, id],
    )?;
    Ok(n == 1)
}

/// Restore a quarantined post to public. Verdict history is cleared;
/// the permanent record lives in audit.log. True only when a
/// quarantined row moved (pending posts verify via set_verdict).
pub fn restore(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    let n = super::exec_cached(conn, 
        "UPDATE posts SET moderation_status='verified', moderation_label='', moderation_reason='', moderated_at=strftime('%s','now') WHERE id=? AND moderation_status='quarantined'",
        params![id],
    )?;
    Ok(n == 1)
}

/// Promote due schedules, delete expired. Returns (promoted, deleted).
pub fn sweep(conn: &Connection, now: i64) -> rusqlite::Result<(i64, i64)> {
    let promoted = super::exec_cached(conn, 
        "UPDATE posts SET status='published', updated_at=CURRENT_TIMESTAMP WHERE status='scheduled' AND scheduled_at IS NOT NULL AND scheduled_at<=?",
        params![now],
    )? as i64;
    let deleted = super::exec_cached(conn, "DELETE FROM posts WHERE expires_at IS NOT NULL AND expires_at<=?", params![now])? as i64;
    Ok((promoted, deleted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::test_pool;

    fn anon(slug: &'static str, domain: &'static str) -> NewPost {
        NewPost {
            id: format!("01TEST{slug}"),
            slug: slug.to_string(),
            domain: domain.to_string(),
            content: "body".to_string(),
            title: "T".to_string(),
            format: "markdown".to_string(),
            edit_token_hash: format!("tok-{slug}-{domain}"),
            edit_token: format!("raw-{slug}-{domain}"),
            author_id: None,
            status: "published".to_string(),
            scheduled_at: None,
            expires_at: None,
            builder_doc: String::new(),
            builder_fonts: String::new(),
            description: String::new(),
            visibility: "public".to_string(),
        }
    }

    #[test]
    fn create_get_slug_namespaces() {
        let (_pool, c) = test_pool();
        let p = anon("hello", "");
        super::create(&c, &p).unwrap();
        assert!(super::is_slug_taken(&c, "hello", "").unwrap());
        assert!(!super::is_slug_taken(&c, "hello", "x.com").unwrap());
        // Same slug on another domain is fine.
        let mut q = anon("hello", "x.com");
        q.id = "01TESThello2".to_string();
        q.edit_token_hash = "tok-hello-x".to_string();
        super::create(&c, &q).unwrap();
        let got = super::by_slug(&c, "hello", "x.com").unwrap().unwrap();
        assert_eq!(got.domain, "x.com");
        assert!(got.is_visible(9999999999));
        assert!(got.is_indexed());
        // Duplicate in the same namespace fails.
        assert!(super::create(&c, &p).is_err());
        let t = super::by_token_hash(&c, &p.edit_token_hash).unwrap().unwrap();
        assert_eq!(t.slug, "hello");
        assert!(!t.edit_token_hash.is_empty());
        assert!(t.last_viewed_at.is_none());
        assert_eq!(t.moderation_status, "pending");
        assert!(super::by_id(&c, "nope").unwrap().is_none());
    }

    #[test]
    fn claim_only_unclaimed() {
        let (_pool, c) = test_pool();
        let uid = crate::db::users::create(&c, "a@t.id", "", "h").unwrap();
        super::create(&c, &anon("c1", "")).unwrap();
        let id: String = c.query_row("SELECT id FROM posts WHERE slug='c1'", [], |r| r.get(0)).unwrap();
        assert!(super::claim(&c, &id, uid).unwrap());
        assert!(!super::claim(&c, &id, uid + 1).unwrap());
        assert_eq!(super::list_by_author(&c, uid).unwrap().len(), 1);
    }

    #[test]
    fn update_delete_and_views() {
        let (_pool, c) = test_pool();
        super::create(&c, &anon("u1", "")).unwrap();
        let id: String = c.query_row("SELECT id FROM posts WHERE slug='u1'", [], |r| r.get(0)).unwrap();
        super::update_content(
            &c,
            &id,
            &ContentUpdate { content: "new", title: "NT", format: "html", slug: "u1", status: "draft", scheduled_at: None, expires_at: None, builder_doc: "", builder_fonts: "" },
        )
        .unwrap();
        let got = super::by_id(&c, &id).unwrap().unwrap();
        assert_eq!(got.title, "NT");
        assert!(!got.is_visible(9999999999));
        super::update_settings(
            &c,
            &id,
            &SettingsUpdate { slug: "u2", title: "NT2", description: "d", thumbnail: "t", body_font: "sans", visibility: "private", password_hash: "h" },
        )
        .unwrap();
        let got = super::by_slug(&c, "u2", "").unwrap().unwrap();
        assert!(!got.is_indexed());
        assert_eq!(got.body_font, "sans");
        super::increment_view(&c, &id).unwrap();
        super::increment_view(&c, &id).unwrap();
        let got = super::by_id(&c, &id).unwrap().unwrap();
        assert_eq!(got.view_count, 2);
        assert!(got.last_viewed_at.is_some());
        assert!(!super::delete_owned(&c, &id, 4242).unwrap());
        super::delete(&c, &id).unwrap();
        assert!(super::by_id(&c, &id).unwrap().is_none());
    }

    #[test]
    fn sweep_promotes_and_expires() {
        let (_pool, c) = test_pool();
        let mut fut = anon("sched", "");
        fut.id = "01TESTsched".to_string();
        fut.edit_token_hash = "tok-sched".to_string();
        fut.status = "scheduled".to_string();
        fut.scheduled_at = Some(1000);
        super::create(&c, &fut).unwrap();
        let mut exp = anon("gone", "");
        exp.id = "01TESTgone".to_string();
        exp.edit_token_hash = "tok-gone".to_string();
        exp.expires_at = Some(1000);
        super::create(&c, &exp).unwrap();
        let (promoted, deleted) = super::sweep(&c, 999).unwrap();
        assert_eq!((promoted, deleted), (0, 0));
        let (promoted, deleted) = super::sweep(&c, 1001).unwrap();
        assert_eq!((promoted, deleted), (1, 1));
        assert_eq!(super::by_slug(&c, "sched", "").unwrap().unwrap().status, "published");
        assert!(super::by_slug(&c, "gone", "").unwrap().is_none());
    }

    #[test]
    fn moderation_and_domains() {
        let (_pool, c) = test_pool();
        super::create(&c, &anon("m1", "")).unwrap();
        super::create(&c, &anon("m2", "")).unwrap();
        assert_eq!(super::list_pending_moderation(&c, 50).unwrap().len(), 2);
        let id: String = c.query_row("SELECT id FROM posts WHERE slug='m1'", [], |r| r.get(0)).unwrap();
        super::verify(&c, &id).unwrap();
        assert_eq!(super::by_id(&c, &id).unwrap().unwrap().moderation_status, "verified");
        assert_eq!(super::list_pending_moderation(&c, 50).unwrap().len(), 1);
        assert!(super::move_domain(&c, &id, "x.com").unwrap());
        assert!(super::by_slug(&c, "m1", "x.com").unwrap().is_some());
        assert_eq!(super::count_by_domain(&c, "x.com").unwrap(), 1);
        assert_eq!(super::list_by_domain(&c, "x.com").unwrap().len(), 1);
        // Different slug moves fine; duplicate slug is blocked.
        let id2: String = c.query_row("SELECT id FROM posts WHERE slug='m2'", [], |r| r.get(0)).unwrap();
        assert!(super::move_domain(&c, &id2, "x.com").unwrap());
        let mut dup = anon("m1", "");
        dup.id = "01TESTdup".to_string();
        dup.edit_token_hash = "tok-dup".to_string();
        super::create(&c, &dup).unwrap();
        let dup_id: String = c.query_row("SELECT id FROM posts WHERE slug='m1' AND domain=''", [], |r| r.get(0)).unwrap();
        assert!(!super::move_domain(&c, &dup_id, "x.com").unwrap());
        assert!(!super::move_domain(&c, "missing-id", "x.com").unwrap());
    }

    #[test]
    fn review_queue_verdict_and_restore() {
        let (_pool, c) = test_pool();
        // anon pending + owned pending.
        super::create(&c, &anon("q1", "")).unwrap();
        let uid = crate::db::users::create(&c, "q@t.id", "", "h").unwrap();
        let mut owned = anon("q2", "");
        owned.id = "01TESTq2".to_string();
        owned.edit_token_hash = "tok-q2".to_string();
        owned.author_id = Some(uid);
        super::create(&c, &owned).unwrap();
        let id1: String = c.query_row("SELECT id FROM posts WHERE slug='q1'", [], |r| r.get(0)).unwrap();
        // Queue: pending first, anon first.
        let q = super::list_review_queue(&c, 50).unwrap();
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].slug, "q1");
        assert!(q[0].moderation_label.is_empty() && q[0].moderated_at.is_none());
        let (pending, held, quarantined) = super::count_by_moderation(&c).unwrap();
        assert_eq!((pending, held, quarantined), (2, 0, 0));
        // Quarantine hides the post everywhere is_visible matters.
        assert!(super::set_verdict(&c, &id1, "quarantined", "spam", "Bulk pharma links").unwrap());
        let got = super::by_id(&c, &id1).unwrap().unwrap();
        assert_eq!((got.moderation_label.as_str(), got.moderation_reason.as_str()), ("spam", "Bulk pharma links"));
        assert!(got.moderated_at.is_some());
        assert!(!got.is_visible(9999999999));
        let q = super::list_review_queue(&c, 50).unwrap();
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].slug, "q2", "pending sorts before quarantined");
        assert_eq!(q[1].slug, "q1");
        let (pending, held, quarantined) = super::count_by_moderation(&c).unwrap();
        assert_eq!((pending, held, quarantined), (1, 0, 1));
        // Restore returns it to public; verdict history cleared.
        assert!(super::restore(&c, &id1).unwrap());
        let got = super::by_id(&c, &id1).unwrap().unwrap();
        assert_eq!(got.moderation_status, "verified");
        assert!(got.moderation_label.is_empty());
        assert!(got.is_visible(9999999999));
        // Restoring a non-quarantined post is a no-op; the untouched
        // pending post still queues.
        assert!(!super::restore(&c, &id1).unwrap());
        let q = super::list_review_queue(&c, 50).unwrap();
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].slug, "q2");
    }

    #[test]
    fn visible_filters_status() {
        let (_pool, c) = test_pool();
        super::create(&c, &anon("v1", "")).unwrap();
        let mut d = anon("v2", "");
        d.id = "01TESTv2".to_string();
        d.edit_token_hash = "tok-v2".to_string();
        d.status = "draft".to_string();
        super::create(&c, &d).unwrap();
        assert_eq!(super::all_visible(&c, 9999999999).unwrap().len(), 1);
    }
}
