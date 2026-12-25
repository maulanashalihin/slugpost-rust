//! User-configured AI providers for in-editor rewrite (dulak pattern).
//! api_key_enc holds the raw key (v2 parity: never serialized to clients,
//! surfaced via masked DTOs only). IDs are TEXT ULIDs.

use rusqlite::{params, Connection, OptionalExtension};

pub struct ProviderRow {
    pub id: String,
    #[allow(dead_code)]
    pub user_id: i64,
    pub name: String,
    pub driver: String,
    pub base_url: String,
    pub api_key: String,
    pub models_json: String,
    pub default_model: String,
    pub is_default: bool,
    pub max_tokens: i64,
}

fn map_row(r: &rusqlite::Row) -> rusqlite::Result<ProviderRow> {
    Ok(ProviderRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        name: r.get(2)?,
        driver: r.get(3)?,
        base_url: r.get(4)?,
        api_key: r.get(5)?,
        models_json: r.get(6)?,
        default_model: r.get(7)?,
        is_default: r.get::<_, i64>(8)? != 0,
        max_tokens: r.get(9)?,
    })
}

pub fn list_by_user(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<ProviderRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, user_id, name, driver, base_url, api_key_enc, models_json, default_model, is_default, max_tokens FROM ai_providers WHERE user_id=? ORDER BY name",
    )?;
    let rows = stmt.query_map(params![user_id], map_row)?;
    rows.collect()
}

pub fn get(conn: &Connection, id: &str, user_id: i64) -> rusqlite::Result<Option<ProviderRow>> {
    conn.query_row(
        "SELECT id, user_id, name, driver, base_url, api_key_enc, models_json, default_model, is_default, max_tokens FROM ai_providers WHERE id=? AND user_id=?",
        params![id, user_id],
        map_row,
    )
    .optional()
}

#[allow(clippy::too_many_arguments)]
pub fn create(
    conn: &mut Connection,
    id: &str,
    user_id: i64,
    name: &str,
    driver: &str,
    base_url: &str,
    api_key: &str,
    models_json: &str,
    default_model: &str,
    is_default: bool,
    max_tokens: i64,
) -> rusqlite::Result<()> {
    let tx = conn.savepoint()?;
    if is_default {
        tx.execute(
            "UPDATE ai_providers SET is_default=0 WHERE user_id=?",
            params![user_id],
        )?;
    }
    tx.execute(
        "INSERT INTO ai_providers(id, user_id, name, driver, base_url, api_key_enc, models_json, default_model, is_default, max_tokens) VALUES(?,?,?,?,?,?,?,?,?,?)",
        params![id, user_id, name, driver, base_url, api_key, models_json, default_model, is_default as i64, max_tokens],
    )?;
    tx.commit()
}

#[allow(clippy::too_many_arguments)]
pub fn update(
    conn: &mut Connection,
    id: &str,
    user_id: i64,
    name: &str,
    driver: &str,
    base_url: &str,
    api_key: Option<&str>,
    models_json: &str,
    default_model: &str,
    is_default: bool,
    max_tokens: i64,
) -> rusqlite::Result<bool> {
    let tx = conn.savepoint()?;
    if is_default {
        tx.execute(
            "UPDATE ai_providers SET is_default=0 WHERE user_id=?",
            params![user_id],
        )?;
    }
    let n = if let Some(key) = api_key {
        tx.execute(
            "UPDATE ai_providers SET name=?, driver=?, base_url=?, api_key_enc=?, models_json=?, default_model=?, is_default=?, max_tokens=? WHERE id=? AND user_id=?",
            params![name, driver, base_url, key, models_json, default_model, is_default as i64, max_tokens, id, user_id],
        )?
    } else {
        tx.execute(
            "UPDATE ai_providers SET name=?, driver=?, base_url=?, models_json=?, default_model=?, is_default=?, max_tokens=? WHERE id=? AND user_id=?",
            params![name, driver, base_url, models_json, default_model, is_default as i64, max_tokens, id, user_id],
        )?
    };
    tx.commit()?;
    Ok(n > 0)
}

/// Owner-only delete. Returns (deleted, was_default).
pub fn delete_owned(conn: &Connection, id: &str, user_id: i64) -> rusqlite::Result<(bool, bool)> {
    let was_default: Option<i64> = conn
        .query_row(
            "SELECT is_default FROM ai_providers WHERE id=? AND user_id=?",
            params![id, user_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(d) = was_default else {
        return Ok((false, false));
    };
    super::exec_cached(
        conn,
        "DELETE FROM ai_providers WHERE id=? AND user_id=?",
        params![id, user_id],
    )?;
    Ok((true, d != 0))
}

/// Mark one provider default (owner-checked). Returns false if missing.
pub fn set_default(conn: &mut Connection, id: &str, user_id: i64) -> rusqlite::Result<bool> {
    let tx = conn.savepoint()?;
    let n: i64 = tx.query_row(
        "SELECT COUNT(*) FROM ai_providers WHERE id=? AND user_id=?",
        params![id, user_id],
        |r| r.get(0),
    )?;
    if n == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE ai_providers SET is_default=0 WHERE user_id=?",
        params![user_id],
    )?;
    tx.execute(
        "UPDATE ai_providers SET is_default=1 WHERE id=? AND user_id=?",
        params![id, user_id],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Provenance for one hotlinked stock photo handed to the builder
/// (see migrations/00021). `blocked` is the takedown switch: blocked
/// URLs are excluded from future search results and rejected at
/// builder publish time.
pub struct ImageSourceRow {
    pub url: String,
    pub source_url: String,
    pub creator: String,
    pub license_name: String,
    pub license_url: String,
    pub source: String,
    pub blocked: bool,
}

pub struct NewImageSource {
    pub url: String,
    pub source_url: String,
    pub creator: String,
    pub license_name: String,
    pub license_url: String,
    pub source: String,
    pub width: i64,
    pub height: i64,
}

fn map_image_row(r: &rusqlite::Row) -> rusqlite::Result<ImageSourceRow> {
    Ok(ImageSourceRow {
        url: r.get(0)?,
        source_url: r.get(1)?,
        creator: r.get(2)?,
        license_name: r.get(3)?,
        license_url: r.get(4)?,
        source: r.get(5)?,
        blocked: r.get::<_, i64>(8)? != 0,
    })
}

const IMAGE_COLS: &str =
    "url, source_url, creator, license_name, license_url, source, width, height, blocked";

/// Record provenance for images handed to one user. Existing rows win
/// (first recorder owns the audit trail); duplicates are ignored.
pub fn record_image_sources(
    conn: &mut Connection,
    user_id: i64,
    query: &str,
    images: &[NewImageSource],
) -> rusqlite::Result<()> {
    let tx = conn.savepoint()?;
    for im in images {
        tx.execute(
            "INSERT OR IGNORE INTO ai_image_sources(url, source_url, creator, license_name, license_url, source, width, height, query, user_id) VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![im.url, im.source_url, im.creator, im.license_name, im.license_url, im.source, im.width, im.height, query, user_id],
        )?;
    }
    tx.commit()
}

/// Provenance rows for the given URLs (any subset may be missing).
pub fn image_sources_by_urls(
    conn: &Connection,
    urls: &[String],
) -> rusqlite::Result<Vec<ImageSourceRow>> {
    if urls.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = urls.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let sql = format!("SELECT {IMAGE_COLS} FROM ai_image_sources WHERE url IN ({placeholders})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(urls.iter()), map_image_row)?;
    rows.collect()
}

/// All currently blocked (taken-down) image URLs, for result filtering.
pub fn blocked_image_urls(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT url FROM ai_image_sources WHERE blocked=1")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::test_pool;

    fn mk(c: &mut Connection, uid: i64, name: &str, def: bool) {
        create(
            c,
            &format!("id-{name}"),
            uid,
            name,
            "openai",
            "https://x.test/v1",
            "k",
            "[\"m\"]",
            "m",
            def,
            0,
        )
        .unwrap();
    }

    #[test]
    fn crud_and_default_promotion() {
        let (_pool, mut c) = test_pool();
        let uid = crate::db::users::create(&c, "a@t.id", "", "h").unwrap();
        mk(&mut c, uid, "a", true);
        mk(&mut c, uid, "b", false);
        assert_eq!(list_by_user(&c, uid).unwrap().len(), 2);
        // new default clears the old one
        mk(&mut c, uid, "c", true);
        let defs: Vec<_> = list_by_user(&c, uid)
            .unwrap()
            .into_iter()
            .filter(|p| p.is_default)
            .collect();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "c");
        // update without key keeps it
        assert!(update(
            &mut c,
            "id-b",
            uid,
            "b2",
            "openai",
            "https://x.test/v1",
            None,
            "[\"m\"]",
            "m",
            false,
            100
        )
        .unwrap());
        assert_eq!(get(&c, "id-b", uid).unwrap().unwrap().api_key, "k");
        // delete the default → caller promotes first remaining
        let (gone, was_def) = delete_owned(&c, "id-c", uid).unwrap();
        assert!(gone && was_def);
        assert!(set_default(&mut c, "id-a", uid).unwrap());
        assert!(get(&c, "id-a", uid).unwrap().unwrap().is_default);
        assert!(!delete_owned(&c, "nope", uid).unwrap().0);
    }

    #[test]
    fn image_source_provenance_and_blocked() {
        let (_pool, mut c) = test_pool();
        let uid = crate::db::users::create(&c, "img@t.id", "", "h").unwrap();
        let mk = |url: &str| NewImageSource {
            url: url.to_string(),
            source_url: "https://source.test/x".into(),
            creator: "Jane Doe".into(),
            license_name: "CC BY 4.0".into(),
            license_url: "https://creativecommons.org/licenses/by/4.0/".into(),
            source: "Openverse".into(),
            width: 800,
            height: 600,
        };
        record_image_sources(
            &mut c,
            uid,
            "cats",
            &[mk("https://img.test/a.jpg"), mk("https://img.test/b.jpg")],
        )
        .unwrap();
        // Re-recording is idempotent (INSERT OR IGNORE on url).
        record_image_sources(&mut c, uid, "cats", &[mk("https://img.test/a.jpg")]).unwrap();
        let rows = image_sources_by_urls(
            &c,
            &[
                "https://img.test/a.jpg".into(),
                "https://img.test/missing.jpg".into(),
            ],
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].creator, "Jane Doe");
        assert!(!rows[0].blocked);
        assert!(blocked_image_urls(&c).unwrap().is_empty());
        // Takedown: flip blocked directly (admin action).
        c.execute(
            "UPDATE ai_image_sources SET blocked=1 WHERE url='https://img.test/a.jpg'",
            [],
        )
        .unwrap();
        assert_eq!(
            blocked_image_urls(&c).unwrap(),
            vec!["https://img.test/a.jpg".to_string()]
        );
        let rows = image_sources_by_urls(&c, &["https://img.test/a.jpg".into()]).unwrap();
        assert!(rows[0].blocked);
    }
}
