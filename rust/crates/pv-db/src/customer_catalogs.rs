//! Customer catalog masters (`identification_types`, `person_types`,
//! `regime_types`, `client_types`, `commercial_activities`), matching
//! `packages/server/src/trpc/routers/customerCatalogs.ts`.

use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomerCatalogKind {
    IdentificationTypes,
    PersonTypes,
    RegimeTypes,
    ClientTypes,
    CommercialActivities,
}

impl CustomerCatalogKind {
    /// Maps a tRPC router name (`identificationTypes`, ...) to its catalog.
    pub fn from_router(router: &str) -> Option<Self> {
        Some(match router {
            "identificationTypes" => Self::IdentificationTypes,
            "personTypes" => Self::PersonTypes,
            "regimeTypes" => Self::RegimeTypes,
            "clientTypes" => Self::ClientTypes,
            "commercialActivities" => Self::CommercialActivities,
            _ => return None,
        })
    }

    pub fn singular_name(self) -> &'static str {
        match self {
            Self::IdentificationTypes => "Identification Type",
            Self::PersonTypes => "Person Type",
            Self::RegimeTypes => "Regime Type",
            Self::ClientTypes => "Client Type",
            Self::CommercialActivities => "Commercial Activity",
        }
    }

    pub fn entity_type(self) -> &'static str {
        match self {
            Self::IdentificationTypes => "identification_types",
            Self::PersonTypes => "person_types",
            Self::RegimeTypes => "regime_types",
            Self::ClientTypes => "client_types",
            Self::CommercialActivities => "commercial_activities",
        }
    }

    fn select_by_id_sql(self) -> &'static str {
        match self {
            Self::IdentificationTypes => {
                "SELECT id, tenant_id, code, name, description, COALESCE(is_active, 1), created_at, updated_at FROM identification_types WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
            }
            Self::PersonTypes => {
                "SELECT id, tenant_id, code, name, description, COALESCE(is_active, 1), created_at, updated_at FROM person_types WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
            }
            Self::RegimeTypes => {
                "SELECT id, tenant_id, code, name, description, COALESCE(is_active, 1), created_at, updated_at FROM regime_types WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
            }
            Self::ClientTypes => {
                "SELECT id, tenant_id, code, name, description, COALESCE(is_active, 1), created_at, updated_at FROM client_types WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
            }
            Self::CommercialActivities => {
                "SELECT id, tenant_id, code, name, description, COALESCE(is_active, 1), created_at, updated_at FROM commercial_activities WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
            }
        }
    }

    fn find_by_code_sql(self) -> &'static str {
        match self {
            Self::IdentificationTypes => {
                "SELECT id FROM identification_types WHERE tenant_id = ?1 AND code = ?2 LIMIT 1"
            }
            Self::PersonTypes => {
                "SELECT id FROM person_types WHERE tenant_id = ?1 AND code = ?2 LIMIT 1"
            }
            Self::RegimeTypes => {
                "SELECT id FROM regime_types WHERE tenant_id = ?1 AND code = ?2 LIMIT 1"
            }
            Self::ClientTypes => {
                "SELECT id FROM client_types WHERE tenant_id = ?1 AND code = ?2 LIMIT 1"
            }
            Self::CommercialActivities => {
                "SELECT id FROM commercial_activities WHERE tenant_id = ?1 AND code = ?2 LIMIT 1"
            }
        }
    }

    fn find_by_name_sql(self) -> &'static str {
        match self {
            Self::IdentificationTypes => {
                "SELECT id FROM identification_types WHERE tenant_id = ?1 AND name = ?2 LIMIT 1"
            }
            Self::PersonTypes => {
                "SELECT id FROM person_types WHERE tenant_id = ?1 AND name = ?2 LIMIT 1"
            }
            Self::RegimeTypes => {
                "SELECT id FROM regime_types WHERE tenant_id = ?1 AND name = ?2 LIMIT 1"
            }
            Self::ClientTypes => {
                "SELECT id FROM client_types WHERE tenant_id = ?1 AND name = ?2 LIMIT 1"
            }
            Self::CommercialActivities => {
                "SELECT id FROM commercial_activities WHERE tenant_id = ?1 AND name = ?2 LIMIT 1"
            }
        }
    }

    fn insert_sql(self) -> &'static str {
        match self {
            Self::IdentificationTypes => {
                "INSERT INTO identification_types (id, tenant_id, code, name, description, is_active, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)"
            }
            Self::PersonTypes => {
                "INSERT INTO person_types (id, tenant_id, code, name, description, is_active, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)"
            }
            Self::RegimeTypes => {
                "INSERT INTO regime_types (id, tenant_id, code, name, description, is_active, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)"
            }
            Self::ClientTypes => {
                "INSERT INTO client_types (id, tenant_id, code, name, description, is_active, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)"
            }
            Self::CommercialActivities => {
                "INSERT INTO commercial_activities (id, tenant_id, code, name, description, is_active, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)"
            }
        }
    }

    fn update_sql(self) -> &'static str {
        match self {
            Self::IdentificationTypes => {
                "UPDATE identification_types SET code = ?1, name = ?2, description = ?3, is_active = ?4, updated_at = ?5 WHERE id = ?6 AND tenant_id = ?7"
            }
            Self::PersonTypes => {
                "UPDATE person_types SET code = ?1, name = ?2, description = ?3, is_active = ?4, updated_at = ?5 WHERE id = ?6 AND tenant_id = ?7"
            }
            Self::RegimeTypes => {
                "UPDATE regime_types SET code = ?1, name = ?2, description = ?3, is_active = ?4, updated_at = ?5 WHERE id = ?6 AND tenant_id = ?7"
            }
            Self::ClientTypes => {
                "UPDATE client_types SET code = ?1, name = ?2, description = ?3, is_active = ?4, updated_at = ?5 WHERE id = ?6 AND tenant_id = ?7"
            }
            Self::CommercialActivities => {
                "UPDATE commercial_activities SET code = ?1, name = ?2, description = ?3, is_active = ?4, updated_at = ?5 WHERE id = ?6 AND tenant_id = ?7"
            }
        }
    }

    fn delete_sql(self) -> &'static str {
        match self {
            Self::IdentificationTypes => {
                "DELETE FROM identification_types WHERE id = ?1 AND tenant_id = ?2"
            }
            Self::PersonTypes => "DELETE FROM person_types WHERE id = ?1 AND tenant_id = ?2",
            Self::RegimeTypes => "DELETE FROM regime_types WHERE id = ?1 AND tenant_id = ?2",
            Self::ClientTypes => "DELETE FROM client_types WHERE id = ?1 AND tenant_id = ?2",
            Self::CommercialActivities => {
                "DELETE FROM commercial_activities WHERE id = ?1 AND tenant_id = ?2"
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerCatalogItemRow {
    pub id: String,
    pub tenant_id: String,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct CustomerCatalogListInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerCatalogListResult {
    pub items: Vec<CustomerCatalogItemRow>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone)]
pub struct CreateCustomerCatalogItemInput {
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateCustomerCatalogItemInput {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Error)]
pub enum CustomerCatalogWriteError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for CustomerCatalogWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

fn map_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CustomerCatalogItemRow> {
    Ok(CustomerCatalogItemRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        code: r.get(2)?,
        name: r.get(3)?,
        description: r.get(4)?,
        is_active: r.get::<_, i64>(5)? != 0,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

fn ensure_uniqueness(
    conn: &Connection,
    kind: CustomerCatalogKind,
    tenant_id: &str,
    exclude_id: Option<&str>,
    code: Option<&str>,
    name: Option<&str>,
) -> Result<(), CustomerCatalogWriteError> {
    let lower = kind.singular_name().to_lowercase();
    if let Some(c) = code {
        let existing: Option<String> = conn
            .prepare_cached(kind.find_by_code_sql())?
            .query_row(params![tenant_id, c], |r| r.get(0))
            .optional()?;
        if existing.as_deref().is_some_and(|id| Some(id) != exclude_id) {
            return Err(CustomerCatalogWriteError::Conflict(format!(
                "A {lower} with this code already exists"
            )));
        }
    }
    if let Some(n) = name {
        let existing: Option<String> = conn
            .prepare_cached(kind.find_by_name_sql())?
            .query_row(params![tenant_id, n], |r| r.get(0))
            .optional()?;
        if existing.as_deref().is_some_and(|id| Some(id) != exclude_id) {
            return Err(CustomerCatalogWriteError::Conflict(format!(
                "A {lower} with this name already exists"
            )));
        }
    }
    Ok(())
}

pub fn list_customer_catalog_items(
    conn: &Connection,
    kind: CustomerCatalogKind,
    tenant_id: &str,
    input: &CustomerCatalogListInput,
) -> Result<CustomerCatalogListResult, DbError> {
    let table = kind.entity_type();
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(code LIKE ? OR name LIKE ? OR description LIKE ?)".to_string());
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat));
    }
    if let Some(active) = input.is_active {
        conds.push("COALESCE(is_active, 1) = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM {table} WHERE {where_sql}");
    let total_items: i64 = conn
        .prepare_cached(&count_sql)?
        .query_row(rusqlite::params_from_iter(vals.iter().cloned()), |r| {
            r.get(0)
        })?;

    let offset = (input.page - 1) * input.per_page;
    let mut list_vals = vals;
    list_vals.push(SqlValue::Integer(input.per_page));
    list_vals.push(SqlValue::Integer(offset));

    let list_sql = format!(
        "SELECT id, tenant_id, code, name, description, COALESCE(is_active, 1), created_at, updated_at
         FROM {table}
         WHERE {where_sql}
         LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare_cached(&list_sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(list_vals), map_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(CustomerCatalogListResult {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

pub fn get_customer_catalog_item_by_id(
    conn: &Connection,
    kind: CustomerCatalogKind,
    tenant_id: &str,
    id: &str,
) -> Result<Option<CustomerCatalogItemRow>, DbError> {
    let mut stmt = conn.prepare_cached(kind.select_by_id_sql())?;
    Ok(stmt.query_row(params![id, tenant_id], map_row).optional()?)
}

pub fn search_customer_catalog_items(
    conn: &Connection,
    kind: CustomerCatalogKind,
    tenant_id: &str,
    q: &str,
    limit: i64,
    is_active: Option<bool>,
) -> Result<Vec<CustomerCatalogItemRow>, DbError> {
    let table = kind.entity_type();
    let pat = format!("%{q}%");
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(active) = is_active {
        conds.push("COALESCE(is_active, 1) = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    conds.push("(code LIKE ? OR name LIKE ? OR description LIKE ?)".to_string());
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat));
    vals.push(SqlValue::Integer(limit));

    let sql = format!(
        "SELECT id, tenant_id, code, name, description, COALESCE(is_active, 1), created_at, updated_at
         FROM {table}
         WHERE {}
         LIMIT ?",
        conds.join(" AND ")
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

pub fn create_customer_catalog_item_tx(
    conn: &mut Connection,
    kind: CustomerCatalogKind,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &CreateCustomerCatalogItemInput,
) -> Result<CustomerCatalogItemRow, CustomerCatalogWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_uniqueness(
        &tx,
        kind,
        tenant_id,
        None,
        Some(&input.code),
        Some(&input.name),
    )?;

    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        kind.insert_sql(),
        params![
            id,
            tenant_id,
            input.code,
            input.name,
            input.description,
            i64::from(input.is_active),
            now,
        ],
    )?;

    let mut sync_data = Map::new();
    sync_data.insert("id".to_string(), json!(id));
    sync_data.insert("code".to_string(), json!(input.code));
    sync_data.insert("name".to_string(), json!(input.name));
    if let Some(ref desc) = input.description {
        sync_data.insert("description".to_string(), json!(desc));
    }
    sync_data.insert("isActive".to_string(), json!(input.is_active));
    let sync_val = Value::Object(sync_data);
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: kind.entity_type(),
            entity_id: &id,
            operation: "create",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let created = tx.query_row(kind.select_by_id_sql(), params![id, tenant_id], map_row)?;
    tx.commit()?;
    Ok(created)
}

pub fn update_customer_catalog_item_tx(
    conn: &mut Connection,
    kind: CustomerCatalogKind,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &UpdateCustomerCatalogItemInput,
) -> Result<CustomerCatalogItemRow, CustomerCatalogWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = tx
        .query_row(
            kind.select_by_id_sql(),
            params![input.id, tenant_id],
            map_row,
        )
        .optional()?;
    let Some(existing) = existing else {
        return Err(CustomerCatalogWriteError::NotFound(format!(
            "{} not found",
            kind.singular_name()
        )));
    };

    ensure_uniqueness(
        &tx,
        kind,
        tenant_id,
        Some(&input.id),
        input.code.as_deref(),
        input.name.as_deref(),
    )?;

    let now = now_iso_utc();
    let next_code = input.code.as_deref().unwrap_or(&existing.code);
    let next_name = input.name.as_deref().unwrap_or(&existing.name);
    let next_desc = match &input.description {
        Some(opt) => opt.as_deref(),
        None => existing.description.as_deref(),
    };
    let next_active = input.is_active.unwrap_or(existing.is_active);

    tx.execute(
        kind.update_sql(),
        params![
            next_code,
            next_name,
            next_desc,
            i64::from(next_active),
            now,
            input.id,
            tenant_id,
        ],
    )?;

    let mut sync_data = Map::new();
    sync_data.insert("id".to_string(), json!(input.id));
    sync_data.insert("updatedAt".to_string(), json!(now));
    if let Some(ref c) = input.code {
        sync_data.insert("code".to_string(), json!(c));
    }
    if let Some(ref n) = input.name {
        sync_data.insert("name".to_string(), json!(n));
    }
    if let Some(ref d) = input.description {
        sync_data.insert("description".to_string(), json!(d));
    }
    if let Some(a) = input.is_active {
        sync_data.insert("isActive".to_string(), json!(a));
    }
    let sync_val = Value::Object(sync_data);
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: kind.entity_type(),
            entity_id: &input.id,
            operation: "update",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let updated = tx.query_row(
        kind.select_by_id_sql(),
        params![input.id, tenant_id],
        map_row,
    )?;
    tx.commit()?;
    Ok(updated)
}

pub fn delete_customer_catalog_item_tx(
    conn: &mut Connection,
    kind: CustomerCatalogKind,
    tenant_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), CustomerCatalogWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = tx
        .query_row(kind.select_by_id_sql(), params![id, tenant_id], map_row)
        .optional()?;
    if existing.is_none() {
        return Err(CustomerCatalogWriteError::NotFound(format!(
            "{} not found",
            kind.singular_name()
        )));
    }

    tx.execute(kind.delete_sql(), params![id, tenant_id])?;

    let sync_val = json!({ "id": id });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: kind.entity_type(),
            entity_id: id,
            operation: "delete",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    tx.commit()?;
    Ok(())
}
