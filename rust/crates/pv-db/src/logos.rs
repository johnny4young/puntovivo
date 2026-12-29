//! Tenant logo catalog CRUD mirroring `packages/server/src/trpc/routers/logos.ts`.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde::Serialize;
use serde_json::json;

use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogoDto {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub image_url: String,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogoListItemDto {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub image_url: String,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
    pub assigned_company_count: i64,
}

#[derive(Debug)]
pub enum LogoWriteError {
    NotFound,
    AssignedToCompany,
    Db(DbError),
}

impl From<DbError> for LogoWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for LogoWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

fn select_logo(conn: &Connection, tenant_id: &str, id: &str) -> Result<Option<LogoDto>, DbError> {
    let row = conn
        .query_row(
            "SELECT id, tenant_id, name, image_url, COALESCE(is_active, 1), created_at, updated_at
             FROM logos
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, tenant_id],
            |r| {
                Ok(LogoDto {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    name: r.get(2)?,
                    image_url: r.get(3)?,
                    is_active: r.get::<_, i64>(4)? != 0,
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

pub fn list_logos(
    conn: &Connection,
    tenant_id: &str,
    include_inactive: bool,
    search: Option<&str>,
) -> Result<Vec<LogoListItemDto>, DbError> {
    let mut clauses = vec!["l.tenant_id = ?".to_string()];
    let mut vals = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(q) = search.filter(|s| !s.is_empty()) {
        let pattern = format!("%{q}%");
        clauses.push("(l.name LIKE ? OR l.image_url LIKE ?)".to_string());
        vals.push(SqlValue::Text(pattern.clone()));
        vals.push(SqlValue::Text(pattern));
    }

    if !include_inactive {
        clauses.push("l.is_active = 1".to_string());
    }

    let sql = format!(
        "SELECT l.id, l.tenant_id, l.name, l.image_url, COALESCE(l.is_active, 1),
                l.created_at, l.updated_at,
                (SELECT count(*) FROM companies c WHERE c.tenant_id = l.tenant_id AND c.logo_id = l.id) AS assigned_company_count
         FROM logos l
         WHERE {}
         ORDER BY l.name ASC",
        clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map(params_from_iter(vals.iter()), |r| {
            Ok(LogoListItemDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                name: r.get(2)?,
                image_url: r.get(3)?,
                is_active: r.get::<_, i64>(4)? != 0,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
                assigned_company_count: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

pub fn create_logo_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    name: &str,
    image_url: &str,
    is_active: bool,
) -> Result<LogoDto, LogoWriteError> {
    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO logos (id, tenant_id, name, image_url, is_active, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![id, tenant_id, name, image_url, i64::from(is_active), now],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "logos",
            entity_id: &id,
            operation: "create",
            data: &json!({
                "id": id,
                "name": name,
                "imageUrl": image_url,
                "isActive": is_active,
            }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    select_logo(tx, tenant_id, &id)?.ok_or(LogoWriteError::NotFound)
}

pub fn update_logo_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    id: &str,
    name: Option<&str>,
    image_url: Option<&str>,
    is_active: Option<bool>,
) -> Result<LogoDto, LogoWriteError> {
    let existing = select_logo(tx, tenant_id, id)?.ok_or(LogoWriteError::NotFound)?;
    let now = now_iso_utc();
    let next_name = name.unwrap_or(&existing.name);
    let next_image_url = image_url.unwrap_or(&existing.image_url);
    let next_is_active = is_active.unwrap_or(existing.is_active);

    tx.execute(
        "UPDATE logos
         SET name = ?1, image_url = ?2, is_active = ?3, updated_at = ?4
         WHERE id = ?5 AND tenant_id = ?6",
        params![
            next_name,
            next_image_url,
            i64::from(next_is_active),
            now,
            id,
            tenant_id
        ],
    )?;

    let mut stmt =
        tx.prepare_cached("SELECT id FROM companies WHERE tenant_id = ?1 AND logo_id = ?2")?;
    let assigned_company_ids: Vec<String> = stmt
        .query_map(params![tenant_id, id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;

    for company_id in &assigned_company_ids {
        tx.execute(
            "UPDATE companies SET logo_url = ?1, updated_at = ?2 WHERE id = ?3",
            params![next_image_url, now, company_id],
        )?;
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "companies",
                entity_id: company_id,
                operation: "update",
                data: &json!({
                    "id": company_id,
                    "logoId": id,
                    "logoUrl": next_image_url,
                    "updatedAt": now,
                }),
                device_id,
                idempotency_key: None,
                operation_id: None,
            },
        )?;
    }

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "logos",
            entity_id: id,
            operation: "update",
            data: &json!({
                "id": id,
                "name": next_name,
                "imageUrl": next_image_url,
                "isActive": next_is_active,
                "updatedAt": now,
            }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    select_logo(tx, tenant_id, id)?.ok_or(LogoWriteError::NotFound)
}

pub fn delete_logo_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), LogoWriteError> {
    if select_logo(tx, tenant_id, id)?.is_none() {
        return Err(LogoWriteError::NotFound);
    }

    let assigned: Option<String> = tx
        .query_row(
            "SELECT id FROM companies WHERE tenant_id = ?1 AND logo_id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    if assigned.is_some() {
        return Err(LogoWriteError::AssignedToCompany);
    }

    tx.execute(
        "DELETE FROM logos WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "logos",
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
