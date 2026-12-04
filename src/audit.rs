//! Audit log (mirrors v2 `AuditService`): JSON-lines append-only file.
//!
//! One line per security-relevant event:
//! `{"ts":"...Z","event":"publish","slug":"x","user_id":"","ip":"1.2.3.4","user_agent":"..."}`
//! Best-effort — a write failure never blocks the request. Lives next to
//! the SQLite file (`{db_parent}/audit.log`) so it survives `dev-reset`.
use std::io::Write;

pub fn path_for(db_path: &str) -> String {
    let parent = std::path::Path::new(db_path).parent().filter(|p| !p.as_os_str().is_empty());
    match parent {
        Some(p) => format!("{}/audit.log", p.to_string_lossy()),
        None => "audit.log".to_string(),
    }
}

/// Best-effort append. Never fails the caller.
pub fn log(db_path: &str, event: &str, slug: &str, user_id: &str, ip: &str, user_agent: &str) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ua: String = user_agent.chars().take(256).collect();
    let line = format!(
        "{{\"ts\":{ts},\"event\":{event:?},\"slug\":{slug:?},\"user_id\":{user_id:?},\"ip\":{ip:?},\"user_agent\":{ua:?}}}\n"
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path_for(db_path)) {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_json_lines_next_to_db() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("app.db");
        let db = db.to_str().unwrap();
        log(db, "publish", "my-post", "", "1.2.3.4", "TestAgent/1.0");
        log("bare.db", "publish", "x", "7", "9.9.9.9", "A");
        let text = std::fs::read_to_string(path_for(db)).unwrap();
        assert!(text.contains("\"event\":\"publish\"") && text.contains("\"slug\":\"my-post\""), "{text}");
        assert!(text.contains("\"ip\":\"1.2.3.4\""), "{text}");
        std::fs::remove_file("audit.log").ok();
    }
}
