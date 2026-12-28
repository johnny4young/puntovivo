//! Runtime metadata helpers backing `/api/health`.

use rusqlite::Connection;
use sha2::{Digest, Sha256};

const FINGERPRINT_HEX_LENGTH: usize = 12;

/// Deterministic 12-char SHA-256 truncation of `db_path`, matching
/// `packages/server/src/lib/runtimeMetadata.ts`.
pub fn fingerprint_db_path(db_path: &str) -> String {
    if db_path == ":memory:" {
        return "memory".to_string();
    }
    let digest = Sha256::digest(db_path.as_bytes());
    hex::encode(digest)[..FINGERPRINT_HEX_LENGTH].to_string()
}

/// Number of applied migrations recorded in `__drizzle_migrations`, or `None`
/// if the tracking table does not exist yet.
pub fn current_schema_version(conn: &Connection) -> Option<i64> {
    conn.query_row("SELECT COUNT(*) FROM __drizzle_migrations", [], |row| {
        row.get(0)
    })
    .ok()
}

/// System-wide count of active rows in `devices`.
pub fn count_active_devices(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM devices WHERE is_active = 1",
        [],
        |row| row.get(0),
    )
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_ts_fingerprint_special_cases() {
        assert_eq!(fingerprint_db_path(":memory:"), "memory");
        let fp = fingerprint_db_path("/tmp/local.db");
        assert_eq!(fp.len(), 12);
        assert_eq!(fp, fingerprint_db_path("/tmp/local.db"));
    }
}
