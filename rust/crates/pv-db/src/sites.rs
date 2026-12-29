//! Sites repository mirroring `packages/server/src/trpc/routers/sites.ts`.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, params, types::Value as SqlValue};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug)]
pub enum SiteWriteError {
    NotFound(&'static str),
    BadRequest {
        error_code: Option<&'static str>,
        message: &'static str,
    },
    Db(DbError),
}

impl From<DbError> for SiteWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for SiteWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteRow {
    pub id: String,
    pub tenant_id: String,
    pub company_id: String,
    pub name: String,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteLocationAssignmentItem {
    pub id: String,
    pub location_id: String,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteLocationAssignmentsResult {
    pub items: Vec<SiteLocationAssignmentItem>,
    pub site_id: String,
    pub location_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CreateSiteInput {
    pub company_id: String,
    pub name: String,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateSiteInput {
    pub id: String,
    pub company_id: Option<String>,
    pub name: Option<String>,
    pub address: Option<Option<String>>,
    pub phone: Option<Option<String>>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct ListSitesInput {
    pub search: Option<String>,
    pub is_active: Option<bool>,
    pub include_inactive: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteListItem {
    pub id: String,
    pub tenant_id: String,
    pub company_id: String,
    pub name: String,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
    pub assigned_location_count: i64,
}

pub fn list_sites(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListSitesInput,
) -> Result<Vec<SiteListItem>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(paired) = paired_site_id {
        conds.push("id = ?".to_string());
        values.push(SqlValue::Text(paired.to_string()));
    }
    if let Some(ref search) = input.search
        && !search.is_empty()
    {
        let pat = format!("%{search}%");
        conds.push("(name LIKE ? OR address LIKE ?)".to_string());
        values.push(SqlValue::Text(pat.clone()));
        values.push(SqlValue::Text(pat));
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        values.push(SqlValue::Integer(i64::from(active)));
    } else if !input.include_inactive {
        conds.push("is_active = 1".to_string());
    }

    let sql = format!(
        "SELECT id, tenant_id, company_id, name, address, phone, is_active, created_at, updated_at
         FROM sites
         WHERE {}
         ORDER BY name ASC",
        conds.join(" AND ")
    );

    let mut stmt = conn.prepare(&sql)?;
    let mut items: Vec<SiteListItem> = stmt
        .query_map(rusqlite::params_from_iter(values), |r| {
            let active_raw: Option<i64> = r.get(6)?;
            Ok(SiteListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                company_id: r.get(2)?,
                name: r.get(3)?,
                address: r.get(4)?,
                phone: r.get(5)?,
                is_active: active_raw.map(|v| v != 0),
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
                assigned_location_count: 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if items.is_empty() {
        return Ok(items);
    }

    let site_ids: Vec<String> = items.iter().map(|s| s.id.clone()).collect();
    let ids_json = serde_json::to_string(&site_ids).unwrap_or_else(|_| "[]".to_string());
    let mut count_stmt = conn.prepare(
        "SELECT site_id, COUNT(*)
         FROM location_x_site
         WHERE tenant_id = ?1
           AND site_id IN (SELECT value FROM json_each(?2))
         GROUP BY site_id",
    )?;
    let mut counts: HashMap<String, i64> = HashMap::new();
    let count_rows = count_stmt.query_map(params![tenant_id, ids_json], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in count_rows {
        let (sid, c) = row?;
        counts.insert(sid, c);
    }
    for item in &mut items {
        item.assigned_location_count = counts.get(&item.id).copied().unwrap_or(0);
    }

    Ok(items)
}

fn map_site_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SiteRow> {
    let active_raw: Option<i64> = r.get(6)?;
    Ok(SiteRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        company_id: r.get(2)?,
        name: r.get(3)?,
        address: r.get(4)?,
        phone: r.get(5)?,
        is_active: active_raw.map(|v| v != 0),
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

fn get_site_row(conn: &Connection, tenant_id: &str, id: &str) -> Result<Option<SiteRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, company_id, name, address, phone, is_active, created_at, updated_at
             FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            map_site_row,
        )
        .optional()?)
}

fn assert_no_paired_hub_clients(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), SiteWriteError> {
    let paired: Option<String> = conn
        .query_row(
            "SELECT id FROM devices
             WHERE tenant_id = ?1
               AND paired_site_id = ?2
               AND is_active = 1
               AND coalesce(authority_role, kind) = 'hub_client'
             LIMIT 1",
            params![tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    if paired.is_some() {
        return Err(SiteWriteError::BadRequest {
            error_code: Some("SITE_HAS_PAIRED_DEVICES"),
            message: "Site has active paired devices. Revoke them before deactivating or deleting it.",
        });
    }
    Ok(())
}

pub fn create_site_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &CreateSiteInput,
) -> Result<SiteRow, SiteWriteError> {
    let company: Option<String> = tx
        .query_row(
            "SELECT id FROM companies WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![input.company_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if company.is_none() {
        return Err(SiteWriteError::NotFound("Company not found"));
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO sites (id, tenant_id, company_id, name, address, phone, is_active, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        params![
            id,
            tenant_id,
            input.company_id,
            input.name,
            input.address,
            input.phone,
            i64::from(input.is_active),
            now,
        ],
    )?;

    let sync_data = json!({
        "id": id,
        "companyId": input.company_id,
        "name": input.name,
        "address": input.address,
        "phone": input.phone,
        "isActive": input.is_active,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sites",
            entity_id: &id,
            operation: "create",
            data: &sync_data,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    get_site_row(tx, tenant_id, &id)?.ok_or(SiteWriteError::NotFound("Site not found"))
}

pub fn update_site_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &UpdateSiteInput,
) -> Result<SiteRow, SiteWriteError> {
    let existing = get_site_row(tx, tenant_id, &input.id)?
        .ok_or(SiteWriteError::NotFound("Site not found"))?;

    if let Some(ref company_id) = input.company_id {
        let company: Option<String> = tx
            .query_row(
                "SELECT id FROM companies WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![company_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if company.is_none() {
            return Err(SiteWriteError::NotFound("Company not found"));
        }
    }

    if input.is_active == Some(false) && existing.is_active == Some(true) {
        assert_no_paired_hub_clients(tx, tenant_id, &input.id)?;
    }

    let now = now_iso_utc();
    let mut set_clauses = vec!["updated_at = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(now.clone())];
    let mut sync_map = Map::new();
    sync_map.insert("id".to_string(), Value::String(input.id.clone()));
    sync_map.insert("updatedAt".to_string(), Value::String(now));

    if let Some(ref company_id) = input.company_id {
        set_clauses.push("company_id = ?".to_string());
        vals.push(SqlValue::Text(company_id.clone()));
        sync_map.insert("companyId".to_string(), Value::String(company_id.clone()));
    }
    if let Some(ref name) = input.name {
        set_clauses.push("name = ?".to_string());
        vals.push(SqlValue::Text(name.clone()));
        sync_map.insert("name".to_string(), Value::String(name.clone()));
    }
    if let Some(ref address) = input.address {
        set_clauses.push("address = ?".to_string());
        vals.push(match address {
            Some(s) => SqlValue::Text(s.clone()),
            None => SqlValue::Null,
        });
        sync_map.insert("address".to_string(), json!(address));
    }
    if let Some(ref phone) = input.phone {
        set_clauses.push("phone = ?".to_string());
        vals.push(match phone {
            Some(s) => SqlValue::Text(s.clone()),
            None => SqlValue::Null,
        });
        sync_map.insert("phone".to_string(), json!(phone));
    }
    if let Some(is_active) = input.is_active {
        set_clauses.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(is_active)));
        sync_map.insert("isActive".to_string(), Value::Bool(is_active));
    }

    vals.push(SqlValue::Text(input.id.clone()));
    vals.push(SqlValue::Text(tenant_id.to_string()));
    tx.execute(
        &format!(
            "UPDATE sites SET {} WHERE id = ? AND tenant_id = ?",
            set_clauses.join(", ")
        ),
        rusqlite::params_from_iter(vals),
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sites",
            entity_id: &input.id,
            operation: "update",
            data: &Value::Object(sync_map),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    get_site_row(tx, tenant_id, &input.id)?.ok_or(SiteWriteError::NotFound("Site not found"))
}

pub fn list_site_location_assignments(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<SiteLocationAssignmentsResult, SiteWriteError> {
    if get_site_row(conn, tenant_id, site_id)?.is_none() {
        return Err(SiteWriteError::NotFound("Site not found"));
    }

    let mut stmt = conn.prepare(
        "SELECT lxs.id, lxs.location_id, l.code, l.name, l.description, l.is_active,
                lxs.created_at, lxs.updated_at
         FROM location_x_site lxs
         INNER JOIN locations l ON lxs.location_id = l.id
         WHERE lxs.tenant_id = ?1 AND lxs.site_id = ?2
         ORDER BY l.name ASC",
    )?;
    let items: Vec<SiteLocationAssignmentItem> = stmt
        .query_map(params![tenant_id, site_id], |r| {
            let active_raw: Option<i64> = r.get(5)?;
            Ok(SiteLocationAssignmentItem {
                id: r.get(0)?,
                location_id: r.get(1)?,
                code: r.get(2)?,
                name: r.get(3)?,
                description: r.get(4)?,
                is_active: active_raw.map(|v| v != 0),
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let location_ids = items.iter().map(|i| i.location_id.clone()).collect();
    Ok(SiteLocationAssignmentsResult {
        items,
        site_id: site_id.to_string(),
        location_ids,
    })
}

pub fn replace_site_location_assignments_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    site_id: &str,
    location_ids: &[String],
) -> Result<Vec<String>, SiteWriteError> {
    if get_site_row(tx, tenant_id, site_id)?.is_none() {
        return Err(SiteWriteError::NotFound("Site not found"));
    }

    let mut seen = HashSet::new();
    let mut unique_ids = Vec::with_capacity(location_ids.len());
    for id in location_ids {
        if seen.insert(id.clone()) {
            unique_ids.push(id.clone());
        }
    }

    if !unique_ids.is_empty() {
        let ids_json = serde_json::to_string(&unique_ids).unwrap_or_else(|_| "[]".to_string());
        let found_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM locations
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
            params![tenant_id, ids_json],
            |r| r.get(0),
        )?;
        if found_count != unique_ids.len() as i64 {
            return Err(SiteWriteError::BadRequest {
                error_code: None,
                message: "One or more selected locations were not found",
            });
        }
    }

    let mut existing_stmt = tx.prepare(
        "SELECT id, location_id FROM location_x_site WHERE tenant_id = ?1 AND site_id = ?2",
    )?;
    let existing: Vec<(String, String)> = existing_stmt
        .query_map(params![tenant_id, site_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(existing_stmt);

    let existing_loc_ids: HashSet<&str> = existing.iter().map(|(_, loc)| loc.as_str()).collect();
    let next_loc_ids: HashSet<&str> = unique_ids.iter().map(String::as_str).collect();

    let removed: Vec<(String, String)> = existing
        .iter()
        .filter(|(_, loc)| !next_loc_ids.contains(loc.as_str()))
        .cloned()
        .collect();
    let added: Vec<(String, String)> = unique_ids
        .iter()
        .filter(|loc| !existing_loc_ids.contains(loc.as_str()))
        .map(|loc| (nanoid_21(), loc.clone()))
        .collect();

    let now = now_iso_utc();
    for (assignment_id, _) in &removed {
        tx.execute(
            "DELETE FROM location_x_site WHERE id = ?1 AND tenant_id = ?2",
            params![assignment_id, tenant_id],
        )?;
    }
    for (assignment_id, location_id) in &added {
        tx.execute(
            "INSERT INTO location_x_site (id, tenant_id, site_id, location_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![assignment_id, tenant_id, site_id, location_id, now],
        )?;
    }

    for (assignment_id, location_id) in &removed {
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "location_x_site",
                entity_id: assignment_id,
                operation: "delete",
                data: &json!({
                    "id": assignment_id,
                    "siteId": site_id,
                    "locationId": location_id,
                }),
                device_id,
                idempotency_key: None,
                operation_id: None,
            },
        )?;
    }
    for (assignment_id, location_id) in &added {
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "location_x_site",
                entity_id: assignment_id,
                operation: "create",
                data: &json!({
                    "id": assignment_id,
                    "siteId": site_id,
                    "locationId": location_id,
                }),
                device_id,
                idempotency_key: None,
                operation_id: None,
            },
        )?;
    }

    Ok(unique_ids)
}

pub fn delete_site_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), SiteWriteError> {
    if get_site_row(tx, tenant_id, id)?.is_none() {
        return Err(SiteWriteError::NotFound("Site not found"));
    }

    let seq_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sequentials WHERE tenant_id = ?1 AND site_id = ?2",
        params![tenant_id, id],
        |r| r.get(0),
    )?;
    if seq_count > 0 {
        return Err(SiteWriteError::BadRequest {
            error_code: None,
            message: "Site has configured sequentials. Deactivate it instead of deleting it.",
        });
    }

    let loc_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM location_x_site WHERE tenant_id = ?1 AND site_id = ?2",
        params![tenant_id, id],
        |r| r.get(0),
    )?;
    if loc_count > 0 {
        return Err(SiteWriteError::BadRequest {
            error_code: None,
            message: "Site has assigned locations. Remove them before deleting the site.",
        });
    }

    assert_no_paired_hub_clients(tx, tenant_id, id)?;

    tx.execute(
        "DELETE FROM sites WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sites",
            entity_id: id,
            operation: "delete",
            data: &json!({ "id": id }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE companies (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL);
             CREATE TABLE sites (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, company_id TEXT NOT NULL,
                name TEXT NOT NULL, address TEXT, phone TEXT, is_active INTEGER DEFAULT 1,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE locations (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, code TEXT NOT NULL,
                name TEXT NOT NULL, description TEXT, is_active INTEGER DEFAULT 1
             );
             CREATE TABLE location_x_site (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, site_id TEXT NOT NULL,
                location_id TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE sequentials (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, site_id TEXT NOT NULL);
             CREATE TABLE devices (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, paired_site_id TEXT,
                kind TEXT NOT NULL, authority_role TEXT, is_active INTEGER DEFAULT 1
             );
             CREATE TABLE sync_outbox (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, status TEXT NOT NULL,
                entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, operation TEXT NOT NULL,
                conflict_policy TEXT NOT NULL, payload TEXT NOT NULL, payload_version INTEGER NOT NULL,
                idempotency_key TEXT, device_id TEXT, depends_on_operation_id TEXT,
                operation_event_id TEXT, attempts INTEGER NOT NULL, priority REAL NOT NULL,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             INSERT INTO companies VALUES ('c1', 't1');
             INSERT INTO locations VALUES ('loc1', 't1', 'A1', 'Shelf A1', NULL, 1);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn site_deactivation_blocked_by_active_paired_hub_client() {
        let mut conn = setup_db();
        let tx = conn.transaction().unwrap();
        let site = create_site_tx(
            &tx,
            "t1",
            None,
            &CreateSiteInput {
                company_id: "c1".to_string(),
                name: "Sucursal Norte".to_string(),
                address: None,
                phone: None,
                is_active: true,
            },
        )
        .unwrap();
        tx.execute(
            "INSERT INTO devices VALUES ('d1', 't1', ?1, 'hub_client', NULL, 1)",
            params![site.id],
        )
        .unwrap();

        let err = update_site_tx(
            &tx,
            "t1",
            None,
            &UpdateSiteInput {
                id: site.id.clone(),
                company_id: None,
                name: None,
                address: None,
                phone: None,
                is_active: Some(false),
            },
        )
        .unwrap_err();
        assert!(matches!(
            err,
            SiteWriteError::BadRequest {
                error_code: Some("SITE_HAS_PAIRED_DEVICES"),
                ..
            }
        ));

        replace_site_location_assignments_tx(&tx, "t1", None, &site.id, &["loc1".to_string()])
            .unwrap();
        let listed = list_site_location_assignments(&tx, "t1", &site.id).unwrap();
        assert_eq!(listed.location_ids, vec!["loc1".to_string()]);
        tx.commit().unwrap();
    }
}
