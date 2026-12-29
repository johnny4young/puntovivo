//! Tenant-scoped What's-New announcements and per-user acknowledgements
//! mirroring `packages/server/src/trpc/routers/whatsNew.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsNewEntryDto {
    pub id: String,
    pub tenant_id: Option<String>,
    pub version: String,
    pub title: String,
    pub body: String,
    pub published_at: String,
    pub created_at: String,
}

#[derive(Debug)]
pub enum WhatsNewError {
    NotFound,
    Db(DbError),
}

impl From<DbError> for WhatsNewError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for WhatsNewError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

pub fn list_unseen_whats_new(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<Vec<WhatsNewEntryDto>, DbError> {
    // NULL-tenant rows are deliberately excluded so no cross-tenant announcement can leak.
    let mut stmt = conn.prepare_cached(
        "SELECT e.id, e.tenant_id, e.version, e.title, e.body, e.published_at, e.created_at
         FROM whats_new_entries e
         WHERE e.tenant_id = ?1
           AND NOT EXISTS (
             SELECT 1 FROM whats_new_acks a
             WHERE a.entry_id = e.id AND a.user_id = ?2
           )
         ORDER BY e.published_at DESC
         LIMIT 20",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, user_id], |r| {
            Ok(WhatsNewEntryDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                version: r.get(2)?,
                title: r.get(3)?,
                body: r.get(4)?,
                published_at: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn mark_whats_new_seen(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    entry_id: &str,
) -> Result<(), WhatsNewError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT id FROM whats_new_entries WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![entry_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(WhatsNewError::NotFound);
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    conn.execute(
        "INSERT OR IGNORE INTO whats_new_acks (id, entry_id, user_id, acknowledged_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, entry_id, user_id, now],
    )?;
    Ok(())
}

pub fn publish_whats_new(
    conn: &Connection,
    tenant_id: &str,
    version: &str,
    title: &str,
    body: &str,
) -> Result<String, DbError> {
    let id = nanoid_21();
    let now = now_iso_utc();
    conn.execute(
        "INSERT INTO whats_new_entries (id, tenant_id, version, title, body, published_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![id, tenant_id, version, title, body, now],
    )?;
    Ok(id)
}
