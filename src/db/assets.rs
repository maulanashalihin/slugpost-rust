//! Uploaded media assets (dulak pattern). IDs are TEXT ULIDs so
//! /media/* URLs are unguessable. S3 deletion stays a service-layer
//! side effect (handler deletes the object first, best-effort).

use rusqlite::{Connection, OptionalExtension, params};

pub struct AssetRow {
    pub id: String,
    #[allow(dead_code)]
    pub user_id: i64,
    pub asset_type: String,
    // Stored URL is legacy; handlers rebuild the proxy URL from s3_key.
    #[allow(dead_code)]
    pub url: String,
    pub mime_type: String,
    pub name: String,
    pub size: i64,
    pub s3_key: String,
    pub created_at: String,
}

fn map_row(r: &rusqlite::Row) -> rusqlite::Result<AssetRow> {
    Ok(AssetRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        asset_type: r.get(2)?,
        url: r.get(3)?,
        mime_type: r.get(4)?,
        name: r.get(5)?,
        size: r.get(6)?,
        s3_key: r.get(7)?,
        created_at: r.get(8)?,
    })
}

const COLS: &str = "id, user_id, type, url, mime_type, name, size, s3_key, created_at";

#[allow(clippy::too_many_arguments)]
pub fn create(
    conn: &Connection,
    id: &str,
    user_id: i64,
    asset_type: &str,
    url: &str,
    mime_type: &str,
    name: &str,
    size: i64,
    s3_key: &str,
) -> rusqlite::Result<()> {
    super::exec_cached(conn, 
        "INSERT INTO assets(id, user_id, type, url, mime_type, name, size, s3_key) VALUES(?,?,?,?,?,?,?,?)",
        params![id, user_id, asset_type, url, mime_type, name, size, s3_key],
    )?;
    Ok(())
}

/// Newest first (v2 GetAssetsByUser). Library entries only: recorded
/// thumbnails (`type='thumbnail'`) count against quota (see `usage`) but
/// never pollute the image library / media picker. Legacy rows with an
/// empty type still list.
pub fn list_by_user(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<AssetRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM assets WHERE user_id=? AND (type='image' OR type='') ORDER BY created_at DESC, id DESC"
    ))?;
    let rows = stmt.query_map(params![user_id], map_row)?;
    rows.collect()
}

/// (count, total size) over ALL recorded objects for quota accounting.
pub fn usage(conn: &Connection, user_id: i64) -> rusqlite::Result<(i64, i64)> {
    conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size),0) FROM assets WHERE user_id=?",
        params![user_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

/// One owned row (post-insert fetch inside the same write transaction).
pub fn get_owned(conn: &Connection, id: &str, user_id: i64) -> rusqlite::Result<Option<AssetRow>> {
    conn.query_row(&format!("SELECT {COLS} FROM assets WHERE id=? AND user_id=?"), params![id, user_id], map_row)
        .optional()
}

/// Owner-only delete. Returns the S3 key so the handler can remove the
/// object (best-effort) after the row is gone.
pub fn delete_owned(conn: &Connection, id: &str, user_id: i64) -> rusqlite::Result<Option<String>> {
    let key: Option<String> = conn
        .query_row("SELECT s3_key FROM assets WHERE id=? AND user_id=?", params![id, user_id], |r| r.get(0))
        .optional()?;
    if key.is_some() {
        super::exec_cached(conn, "DELETE FROM assets WHERE id=? AND user_id=?", params![id, user_id])?;
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::test_pool;

    #[test]
    fn crud() {
        let (_pool, c) = test_pool();
        let uid = crate::db::users::create(&c, "a@t.id", "", "h").unwrap();
        create(&c, "01A", uid, "image", "/media/k", "image/jpeg", "a.jpg", 10, "assets/k.jpg").unwrap();
        create(&c, "01B", uid, "image", "/media/k2", "image/png", "b.png", 20, "assets/k2.png").unwrap();
        create(&c, "01C", uid, "thumbnail", "/media/t", "image/jpeg", "t.jpg", 30, "thumbnails/t.jpg").unwrap();
        let all = list_by_user(&c, uid).unwrap();
        assert_eq!(all.len(), 2, "thumbnails stay out of the library: {all:?}", all = all.iter().map(|a| &a.id).collect::<Vec<_>>());
        // Usage counts every recorded object, thumbnails included.
        assert_eq!(usage(&c, uid).unwrap(), (3, 60));
        assert_eq!(usage(&c, uid + 1).unwrap(), (0, 0));
        assert_eq!(get_owned(&c, "01C", uid).unwrap().unwrap().asset_type, "thumbnail");
        assert!(get_owned(&c, "01C", uid + 1).unwrap().is_none());
        assert_eq!(delete_owned(&c, "01A", uid).unwrap().as_deref(), Some("assets/k.jpg"));
        assert!(delete_owned(&c, "01A", uid).unwrap().is_none());
        assert!(delete_owned(&c, "01B", uid + 1).unwrap().is_none());
    }
}
