//! Geography master data (`countries`, `departments`, `cities`),
//! matching `packages/server/src/trpc/routers/geography/*`.

use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountryRow {
    pub id: String,
    pub tenant_id: String,
    pub code: String,
    pub name: String,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepartmentRow {
    pub id: String,
    pub tenant_id: String,
    pub country_id: Option<String>,
    pub country_code: Option<String>,
    pub country_name: Option<String>,
    pub code: String,
    pub name: String,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CityRow {
    pub id: String,
    pub tenant_id: String,
    pub department_id: String,
    pub country_id: Option<String>,
    pub country_name: Option<String>,
    pub department_code: String,
    pub department_name: String,
    pub code: String,
    pub name: String,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoPage<T> {
    pub items: Vec<T>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone)]
pub struct CountryListInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct DepartmentListInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
    pub country_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CityListInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
    pub department_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CreateCountryInput {
    pub code: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateCountryInput {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct CreateDepartmentInput {
    pub country_id: String,
    pub code: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateDepartmentInput {
    pub id: String,
    pub country_id: Option<String>,
    pub code: Option<String>,
    pub name: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct CreateCityInput {
    pub department_id: String,
    pub code: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateCityInput {
    pub id: String,
    pub department_id: Option<String>,
    pub code: Option<String>,
    pub name: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Error)]
pub enum GeographyWriteError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for GeographyWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

fn map_country(r: &rusqlite::Row<'_>) -> rusqlite::Result<CountryRow> {
    Ok(CountryRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        code: r.get(2)?,
        name: r.get(3)?,
        is_active: r.get::<_, i64>(4)? != 0,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

fn map_department(r: &rusqlite::Row<'_>) -> rusqlite::Result<DepartmentRow> {
    Ok(DepartmentRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        country_id: r.get(2)?,
        country_code: r.get(3)?,
        country_name: r.get(4)?,
        code: r.get(5)?,
        name: r.get(6)?,
        is_active: r.get::<_, i64>(7)? != 0,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

fn map_city(r: &rusqlite::Row<'_>) -> rusqlite::Result<CityRow> {
    Ok(CityRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        department_id: r.get(2)?,
        country_id: r.get(3)?,
        country_name: r.get(4)?,
        department_code: r.get(5)?,
        department_name: r.get(6)?,
        code: r.get(7)?,
        name: r.get(8)?,
        is_active: r.get::<_, i64>(9)? != 0,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

fn total_pages(total_items: i64, per_page: i64) -> i64 {
    if total_items == 0 {
        0
    } else {
        (total_items + per_page - 1) / per_page
    }
}

fn ensure_country_uniqueness(
    conn: &Connection,
    tenant_id: &str,
    exclude_id: Option<&str>,
    code: Option<&str>,
    name: Option<&str>,
) -> Result<(), GeographyWriteError> {
    if let Some(c) = code {
        let existing: Option<String> = conn
            .prepare_cached("SELECT id FROM countries WHERE tenant_id = ?1 AND code = ?2 LIMIT 1")?
            .query_row(params![tenant_id, c], |r| r.get(0))
            .optional()?;
        if existing.as_deref().is_some_and(|id| Some(id) != exclude_id) {
            return Err(GeographyWriteError::Conflict(
                "A country with this code already exists".to_string(),
            ));
        }
    }
    if let Some(n) = name {
        let existing: Option<String> = conn
            .prepare_cached("SELECT id FROM countries WHERE tenant_id = ?1 AND name = ?2 LIMIT 1")?
            .query_row(params![tenant_id, n], |r| r.get(0))
            .optional()?;
        if existing.as_deref().is_some_and(|id| Some(id) != exclude_id) {
            return Err(GeographyWriteError::Conflict(
                "A country with this name already exists".to_string(),
            ));
        }
    }
    Ok(())
}

fn ensure_country_exists(
    conn: &Connection,
    tenant_id: &str,
    country_id: &str,
) -> Result<(), GeographyWriteError> {
    let row: Option<i64> = conn
        .prepare_cached(
            "SELECT COALESCE(is_active, 1) FROM countries WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
        )?
        .query_row(params![tenant_id, country_id], |r| r.get(0))
        .optional()?;
    if row != Some(1) {
        return Err(GeographyWriteError::BadRequest(
            "Selected country was not found or is inactive".to_string(),
        ));
    }
    Ok(())
}

fn ensure_department_uniqueness(
    conn: &Connection,
    tenant_id: &str,
    exclude_id: Option<&str>,
    code: Option<&str>,
    name: Option<&str>,
) -> Result<(), GeographyWriteError> {
    if let Some(c) = code {
        let existing: Option<String> = conn
            .prepare_cached(
                "SELECT id FROM departments WHERE tenant_id = ?1 AND code = ?2 LIMIT 1",
            )?
            .query_row(params![tenant_id, c], |r| r.get(0))
            .optional()?;
        if existing.as_deref().is_some_and(|id| Some(id) != exclude_id) {
            return Err(GeographyWriteError::Conflict(
                "A department with this code already exists".to_string(),
            ));
        }
    }
    if let Some(n) = name {
        let existing: Option<String> = conn
            .prepare_cached(
                "SELECT id FROM departments WHERE tenant_id = ?1 AND name = ?2 LIMIT 1",
            )?
            .query_row(params![tenant_id, n], |r| r.get(0))
            .optional()?;
        if existing.as_deref().is_some_and(|id| Some(id) != exclude_id) {
            return Err(GeographyWriteError::Conflict(
                "A department with this name already exists".to_string(),
            ));
        }
    }
    Ok(())
}

fn ensure_department_exists(
    conn: &Connection,
    tenant_id: &str,
    department_id: &str,
) -> Result<(), GeographyWriteError> {
    let row: Option<i64> = conn
        .prepare_cached(
            "SELECT COALESCE(is_active, 1) FROM departments WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
        )?
        .query_row(params![tenant_id, department_id], |r| r.get(0))
        .optional()?;
    if row != Some(1) {
        return Err(GeographyWriteError::BadRequest(
            "Selected department was not found or is inactive".to_string(),
        ));
    }
    Ok(())
}

fn ensure_city_uniqueness(
    conn: &Connection,
    tenant_id: &str,
    department_id: &str,
    exclude_id: Option<&str>,
    code: Option<&str>,
    name: Option<&str>,
) -> Result<(), GeographyWriteError> {
    if let Some(c) = code {
        let existing: Option<String> = conn
            .prepare_cached("SELECT id FROM cities WHERE tenant_id = ?1 AND code = ?2 LIMIT 1")?
            .query_row(params![tenant_id, c], |r| r.get(0))
            .optional()?;
        if existing.as_deref().is_some_and(|id| Some(id) != exclude_id) {
            return Err(GeographyWriteError::Conflict(
                "A city with this code already exists".to_string(),
            ));
        }
    }
    if let Some(n) = name {
        let existing: Option<String> = conn
            .prepare_cached(
                "SELECT id FROM cities WHERE tenant_id = ?1 AND department_id = ?2 AND name = ?3 LIMIT 1",
            )?
            .query_row(params![tenant_id, department_id, n], |r| r.get(0))
            .optional()?;
        if existing.as_deref().is_some_and(|id| Some(id) != exclude_id) {
            return Err(GeographyWriteError::Conflict(
                "A city with this name already exists in the selected department".to_string(),
            ));
        }
    }
    Ok(())
}

// ============================================================================
// countries
// ============================================================================

pub fn list_countries(
    conn: &Connection,
    tenant_id: &str,
    input: &CountryListInput,
) -> Result<GeoPage<CountryRow>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(code LIKE ? OR name LIKE ?)".to_string());
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat));
    }
    if let Some(active) = input.is_active {
        conds.push("COALESCE(is_active, 1) = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let where_sql = conds.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM countries WHERE {where_sql}");
    let total_items: i64 = conn
        .prepare_cached(&count_sql)?
        .query_row(rusqlite::params_from_iter(vals.iter().cloned()), |r| {
            r.get(0)
        })?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let list_sql = format!(
        "SELECT id, tenant_id, code, name, COALESCE(is_active, 1), created_at, updated_at
         FROM countries
         WHERE {where_sql}
         LIMIT ? OFFSET ?"
    );
    let items = conn
        .prepare_cached(&list_sql)?
        .query_map(rusqlite::params_from_iter(vals), map_country)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(GeoPage {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: total_pages(total_items, input.per_page),
    })
}

pub fn get_country_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<CountryRow>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, tenant_id, code, name, COALESCE(is_active, 1), created_at, updated_at
         FROM countries
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
    )?;
    Ok(stmt
        .query_row(params![id, tenant_id], map_country)
        .optional()?)
}

pub fn search_countries(
    conn: &Connection,
    tenant_id: &str,
    q: &str,
    limit: i64,
    is_active: Option<bool>,
) -> Result<Vec<CountryRow>, DbError> {
    let pat = format!("%{q}%");
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(active) = is_active {
        conds.push("COALESCE(is_active, 1) = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    conds.push("(code LIKE ? OR name LIKE ?)".to_string());
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat));
    vals.push(SqlValue::Integer(limit));
    let sql = format!(
        "SELECT id, tenant_id, code, name, COALESCE(is_active, 1), created_at, updated_at
         FROM countries
         WHERE {}
         LIMIT ?",
        conds.join(" AND ")
    );
    let items = conn
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(vals), map_country)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

pub fn create_country_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &CreateCountryInput,
) -> Result<CountryRow, GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_country_uniqueness(&tx, tenant_id, None, Some(&input.code), Some(&input.name))?;
    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO countries (id, tenant_id, code, name, is_active, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![
            id,
            tenant_id,
            input.code,
            input.name,
            i64::from(input.is_active),
            now
        ],
    )?;
    let sync_val = json!({
        "id": id,
        "code": input.code,
        "name": input.name,
        "isActive": input.is_active,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "countries",
            entity_id: &id,
            operation: "create",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    let row = tx.query_row(
        "SELECT id, tenant_id, code, name, COALESCE(is_active, 1), created_at, updated_at
         FROM countries
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
        params![id, tenant_id],
        map_country,
    )?;
    tx.commit()?;
    Ok(row)
}

pub fn update_country_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &UpdateCountryInput,
) -> Result<CountryRow, GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = tx
        .query_row(
            "SELECT id, tenant_id, code, name, COALESCE(is_active, 1), created_at, updated_at
             FROM countries
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![input.id, tenant_id],
            map_country,
        )
        .optional()?;
    let Some(existing) = existing else {
        return Err(GeographyWriteError::NotFound(
            "Country not found".to_string(),
        ));
    };
    ensure_country_uniqueness(
        &tx,
        tenant_id,
        Some(&input.id),
        input.code.as_deref(),
        input.name.as_deref(),
    )?;
    let now = now_iso_utc();
    let next_code = input.code.as_deref().unwrap_or(&existing.code);
    let next_name = input.name.as_deref().unwrap_or(&existing.name);
    let next_active = input.is_active.unwrap_or(existing.is_active);
    tx.execute(
        "UPDATE countries
         SET code = ?1, name = ?2, is_active = ?3, updated_at = ?4
         WHERE id = ?5 AND tenant_id = ?6",
        params![
            next_code,
            next_name,
            i64::from(next_active),
            now,
            input.id,
            tenant_id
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
    if let Some(a) = input.is_active {
        sync_data.insert("isActive".to_string(), json!(a));
    }
    let sync_val = Value::Object(sync_data);
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "countries",
            entity_id: &input.id,
            operation: "update",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    let row = tx.query_row(
        "SELECT id, tenant_id, code, name, COALESCE(is_active, 1), created_at, updated_at
         FROM countries
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
        params![input.id, tenant_id],
        map_country,
    )?;
    tx.commit()?;
    Ok(row)
}

pub fn delete_country_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: Option<String> = tx
        .query_row(
            "SELECT id FROM countries WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(GeographyWriteError::NotFound(
            "Country not found".to_string(),
        ));
    }
    let assigned: Option<String> = tx
        .query_row(
            "SELECT id FROM departments WHERE tenant_id = ?1 AND country_id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    if assigned.is_some() {
        return Err(GeographyWriteError::Conflict(
            "This country is assigned to one or more departments".to_string(),
        ));
    }
    tx.execute(
        "DELETE FROM countries WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;
    let sync_val = json!({ "id": id });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "countries",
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

// ============================================================================
// departments
// ============================================================================

const DEPT_SELECT_SQL: &str = "SELECT d.id, d.tenant_id, d.country_id, c.code, c.name, d.code, d.name, COALESCE(d.is_active, 1), d.created_at, d.updated_at
 FROM departments d
 LEFT JOIN countries c ON d.country_id = c.id";

pub fn list_departments(
    conn: &Connection,
    tenant_id: &str,
    input: &DepartmentListInput,
) -> Result<GeoPage<DepartmentRow>, DbError> {
    let mut conds = vec!["d.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref cid) = input.country_id
        && !cid.is_empty()
    {
        conds.push("d.country_id = ?".to_string());
        vals.push(SqlValue::Text(cid.clone()));
    }
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(d.code LIKE ? OR d.name LIKE ? OR c.name LIKE ?)".to_string());
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat));
    }
    if let Some(active) = input.is_active {
        conds.push("COALESCE(d.is_active, 1) = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let where_sql = conds.join(" AND ");
    let count_sql = format!(
        "SELECT COUNT(*) FROM departments d LEFT JOIN countries c ON d.country_id = c.id WHERE {where_sql}"
    );
    let total_items: i64 = conn
        .prepare_cached(&count_sql)?
        .query_row(rusqlite::params_from_iter(vals.iter().cloned()), |r| {
            r.get(0)
        })?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let list_sql = format!("{DEPT_SELECT_SQL} WHERE {where_sql} LIMIT ? OFFSET ?");
    let items = conn
        .prepare_cached(&list_sql)?
        .query_map(rusqlite::params_from_iter(vals), map_department)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(GeoPage {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: total_pages(total_items, input.per_page),
    })
}

pub fn get_department_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<DepartmentRow>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT d.id, d.tenant_id, d.country_id, c.code, c.name, d.code, d.name, COALESCE(d.is_active, 1), d.created_at, d.updated_at
         FROM departments d
         LEFT JOIN countries c ON d.country_id = c.id
         WHERE d.id = ?1 AND d.tenant_id = ?2
         LIMIT 1",
    )?;
    Ok(stmt
        .query_row(params![id, tenant_id], map_department)
        .optional()?)
}

pub fn search_departments(
    conn: &Connection,
    tenant_id: &str,
    q: &str,
    limit: i64,
    is_active: Option<bool>,
) -> Result<Vec<DepartmentRow>, DbError> {
    let pat = format!("%{q}%");
    let mut conds = vec!["d.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(active) = is_active {
        conds.push("COALESCE(d.is_active, 1) = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    conds.push("(d.code LIKE ? OR d.name LIKE ? OR c.name LIKE ?)".to_string());
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat));
    vals.push(SqlValue::Integer(limit));
    let sql = format!("{DEPT_SELECT_SQL} WHERE {} LIMIT ?", conds.join(" AND "));
    let items = conn
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(vals), map_department)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

pub fn create_department_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &CreateDepartmentInput,
) -> Result<DepartmentRow, GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_country_exists(&tx, tenant_id, &input.country_id)?;
    ensure_department_uniqueness(&tx, tenant_id, None, Some(&input.code), Some(&input.name))?;
    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO departments (id, tenant_id, country_id, code, name, is_active, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            id,
            tenant_id,
            input.country_id,
            input.code,
            input.name,
            i64::from(input.is_active),
            now
        ],
    )?;
    let sync_val = json!({
        "id": id,
        "countryId": input.country_id,
        "code": input.code,
        "name": input.name,
        "isActive": input.is_active,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "departments",
            entity_id: &id,
            operation: "create",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    let row = tx.query_row(
        "SELECT d.id, d.tenant_id, d.country_id, c.code, c.name, d.code, d.name, COALESCE(d.is_active, 1), d.created_at, d.updated_at
         FROM departments d
         LEFT JOIN countries c ON d.country_id = c.id
         WHERE d.id = ?1 AND d.tenant_id = ?2
         LIMIT 1",
        params![id, tenant_id],
        map_department,
    )?;
    tx.commit()?;
    Ok(row)
}

pub fn update_department_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &UpdateDepartmentInput,
) -> Result<DepartmentRow, GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = tx
        .query_row(
            "SELECT d.id, d.tenant_id, d.country_id, c.code, c.name, d.code, d.name, COALESCE(d.is_active, 1), d.created_at, d.updated_at
             FROM departments d
             LEFT JOIN countries c ON d.country_id = c.id
             WHERE d.id = ?1 AND d.tenant_id = ?2
             LIMIT 1",
            params![input.id, tenant_id],
            map_department,
        )
        .optional()?;
    let Some(existing) = existing else {
        return Err(GeographyWriteError::NotFound(
            "Department not found".to_string(),
        ));
    };
    ensure_department_uniqueness(
        &tx,
        tenant_id,
        Some(&input.id),
        input.code.as_deref(),
        input.name.as_deref(),
    )?;
    if let Some(ref cid) = input.country_id {
        ensure_country_exists(&tx, tenant_id, cid)?;
    }
    let now = now_iso_utc();
    let next_country_id = input
        .country_id
        .as_deref()
        .or(existing.country_id.as_deref());
    let next_code = input.code.as_deref().unwrap_or(&existing.code);
    let next_name = input.name.as_deref().unwrap_or(&existing.name);
    let next_active = input.is_active.unwrap_or(existing.is_active);
    tx.execute(
        "UPDATE departments
         SET country_id = ?1, code = ?2, name = ?3, is_active = ?4, updated_at = ?5
         WHERE id = ?6 AND tenant_id = ?7",
        params![
            next_country_id,
            next_code,
            next_name,
            i64::from(next_active),
            now,
            input.id,
            tenant_id
        ],
    )?;
    let mut sync_data = Map::new();
    sync_data.insert("id".to_string(), json!(input.id));
    sync_data.insert("updatedAt".to_string(), json!(now));
    if let Some(ref cid) = input.country_id {
        sync_data.insert("countryId".to_string(), json!(cid));
    }
    if let Some(ref c) = input.code {
        sync_data.insert("code".to_string(), json!(c));
    }
    if let Some(ref n) = input.name {
        sync_data.insert("name".to_string(), json!(n));
    }
    if let Some(a) = input.is_active {
        sync_data.insert("isActive".to_string(), json!(a));
    }
    let sync_val = Value::Object(sync_data);
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "departments",
            entity_id: &input.id,
            operation: "update",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    let row = tx.query_row(
        "SELECT d.id, d.tenant_id, d.country_id, c.code, c.name, d.code, d.name, COALESCE(d.is_active, 1), d.created_at, d.updated_at
         FROM departments d
         LEFT JOIN countries c ON d.country_id = c.id
         WHERE d.id = ?1 AND d.tenant_id = ?2
         LIMIT 1",
        params![input.id, tenant_id],
        map_department,
    )?;
    tx.commit()?;
    Ok(row)
}

pub fn delete_department_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: Option<String> = tx
        .query_row(
            "SELECT id FROM departments WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(GeographyWriteError::NotFound(
            "Department not found".to_string(),
        ));
    }
    let assigned: Option<String> = tx
        .query_row(
            "SELECT id FROM cities WHERE tenant_id = ?1 AND department_id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    if assigned.is_some() {
        return Err(GeographyWriteError::Conflict(
            "This department is assigned to one or more cities".to_string(),
        ));
    }
    tx.execute(
        "DELETE FROM departments WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;
    let sync_val = json!({ "id": id });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "departments",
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

// ============================================================================
// cities
// ============================================================================

const CITY_SELECT_SQL: &str = "SELECT ci.id, ci.tenant_id, ci.department_id, d.country_id, c.name, d.code, d.name, ci.code, ci.name, COALESCE(ci.is_active, 1), ci.created_at, ci.updated_at
 FROM cities ci
 INNER JOIN departments d ON ci.department_id = d.id
 LEFT JOIN countries c ON d.country_id = c.id";

pub fn list_cities(
    conn: &Connection,
    tenant_id: &str,
    input: &CityListInput,
) -> Result<GeoPage<CityRow>, DbError> {
    let mut conds = vec!["ci.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref did) = input.department_id
        && !did.is_empty()
    {
        conds.push("ci.department_id = ?".to_string());
        vals.push(SqlValue::Text(did.clone()));
    }
    if let Some(active) = input.is_active {
        conds.push("COALESCE(ci.is_active, 1) = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push(
            "(ci.code LIKE ? OR ci.name LIKE ? OR d.name LIKE ? OR c.name LIKE ?)".to_string(),
        );
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat));
    }
    let where_sql = conds.join(" AND ");
    let count_sql = format!(
        "SELECT COUNT(*) FROM cities ci INNER JOIN departments d ON ci.department_id = d.id LEFT JOIN countries c ON d.country_id = c.id WHERE {where_sql}"
    );
    let total_items: i64 = conn
        .prepare_cached(&count_sql)?
        .query_row(rusqlite::params_from_iter(vals.iter().cloned()), |r| {
            r.get(0)
        })?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let list_sql = format!("{CITY_SELECT_SQL} WHERE {where_sql} LIMIT ? OFFSET ?");
    let items = conn
        .prepare_cached(&list_sql)?
        .query_map(rusqlite::params_from_iter(vals), map_city)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(GeoPage {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: total_pages(total_items, input.per_page),
    })
}

pub fn get_city_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<CityRow>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT ci.id, ci.tenant_id, ci.department_id, d.country_id, c.name, d.code, d.name, ci.code, ci.name, COALESCE(ci.is_active, 1), ci.created_at, ci.updated_at
         FROM cities ci
         INNER JOIN departments d ON ci.department_id = d.id
         LEFT JOIN countries c ON d.country_id = c.id
         WHERE ci.id = ?1 AND ci.tenant_id = ?2
         LIMIT 1",
    )?;
    Ok(stmt
        .query_row(params![id, tenant_id], map_city)
        .optional()?)
}

pub fn search_cities(
    conn: &Connection,
    tenant_id: &str,
    q: &str,
    limit: i64,
    is_active: Option<bool>,
    department_id: Option<&str>,
) -> Result<Vec<CityRow>, DbError> {
    let pat = format!("%{q}%");
    let mut conds = vec!["ci.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(active) = is_active {
        conds.push("COALESCE(ci.is_active, 1) = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    if let Some(did) = department_id
        && !did.is_empty()
    {
        conds.push("ci.department_id = ?".to_string());
        vals.push(SqlValue::Text(did.to_string()));
    }
    conds.push("(ci.code LIKE ? OR ci.name LIKE ? OR d.name LIKE ? OR c.name LIKE ?)".to_string());
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat));
    vals.push(SqlValue::Integer(limit));
    let sql = format!("{CITY_SELECT_SQL} WHERE {} LIMIT ?", conds.join(" AND "));
    let items = conn
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(vals), map_city)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

pub fn create_city_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &CreateCityInput,
) -> Result<CityRow, GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_department_exists(&tx, tenant_id, &input.department_id)?;
    ensure_city_uniqueness(
        &tx,
        tenant_id,
        &input.department_id,
        None,
        Some(&input.code),
        Some(&input.name),
    )?;
    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO cities (id, tenant_id, department_id, code, name, is_active, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            id,
            tenant_id,
            input.department_id,
            input.code,
            input.name,
            i64::from(input.is_active),
            now
        ],
    )?;
    let sync_val = json!({
        "id": id,
        "departmentId": input.department_id,
        "code": input.code,
        "name": input.name,
        "isActive": input.is_active,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "cities",
            entity_id: &id,
            operation: "create",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    let row = tx.query_row(
        "SELECT ci.id, ci.tenant_id, ci.department_id, d.country_id, c.name, d.code, d.name, ci.code, ci.name, COALESCE(ci.is_active, 1), ci.created_at, ci.updated_at
         FROM cities ci
         INNER JOIN departments d ON ci.department_id = d.id
         LEFT JOIN countries c ON d.country_id = c.id
         WHERE ci.id = ?1 AND ci.tenant_id = ?2
         LIMIT 1",
        params![id, tenant_id],
        map_city,
    )?;
    tx.commit()?;
    Ok(row)
}

pub fn update_city_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &UpdateCityInput,
) -> Result<CityRow, GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = tx
        .query_row(
            "SELECT ci.id, ci.tenant_id, ci.department_id, d.country_id, c.name, d.code, d.name, ci.code, ci.name, COALESCE(ci.is_active, 1), ci.created_at, ci.updated_at
             FROM cities ci
             INNER JOIN departments d ON ci.department_id = d.id
             LEFT JOIN countries c ON d.country_id = c.id
             WHERE ci.id = ?1 AND ci.tenant_id = ?2
             LIMIT 1",
            params![input.id, tenant_id],
            map_city,
        )
        .optional()?;
    let Some(existing) = existing else {
        return Err(GeographyWriteError::NotFound("City not found".to_string()));
    };
    let next_department_id = if let Some(ref did) = input.department_id {
        ensure_department_exists(&tx, tenant_id, did)?;
        did.as_str()
    } else {
        existing.department_id.as_str()
    };
    let check_name = input.name.as_deref().or_else(|| {
        input
            .department_id
            .is_some()
            .then_some(existing.name.as_str())
    });
    ensure_city_uniqueness(
        &tx,
        tenant_id,
        next_department_id,
        Some(&input.id),
        input.code.as_deref(),
        check_name,
    )?;
    let now = now_iso_utc();
    let next_code = input.code.as_deref().unwrap_or(&existing.code);
    let next_name = input.name.as_deref().unwrap_or(&existing.name);
    let next_active = input.is_active.unwrap_or(existing.is_active);
    tx.execute(
        "UPDATE cities
         SET department_id = ?1, code = ?2, name = ?3, is_active = ?4, updated_at = ?5
         WHERE id = ?6 AND tenant_id = ?7",
        params![
            next_department_id,
            next_code,
            next_name,
            i64::from(next_active),
            now,
            input.id,
            tenant_id
        ],
    )?;
    let mut sync_data = Map::new();
    sync_data.insert("id".to_string(), json!(input.id));
    sync_data.insert("updatedAt".to_string(), json!(now));
    if let Some(ref did) = input.department_id {
        sync_data.insert("departmentId".to_string(), json!(did));
    }
    if let Some(ref c) = input.code {
        sync_data.insert("code".to_string(), json!(c));
    }
    if let Some(ref n) = input.name {
        sync_data.insert("name".to_string(), json!(n));
    }
    if let Some(a) = input.is_active {
        sync_data.insert("isActive".to_string(), json!(a));
    }
    let sync_val = Value::Object(sync_data);
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "cities",
            entity_id: &input.id,
            operation: "update",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    let row = tx.query_row(
        "SELECT ci.id, ci.tenant_id, ci.department_id, d.country_id, c.name, d.code, d.name, ci.code, ci.name, COALESCE(ci.is_active, 1), ci.created_at, ci.updated_at
         FROM cities ci
         INNER JOIN departments d ON ci.department_id = d.id
         LEFT JOIN countries c ON d.country_id = c.id
         WHERE ci.id = ?1 AND ci.tenant_id = ?2
         LIMIT 1",
        params![input.id, tenant_id],
        map_city,
    )?;
    tx.commit()?;
    Ok(row)
}

pub fn delete_city_tx(
    conn: &mut Connection,
    tenant_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), GeographyWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: Option<String> = tx
        .query_row(
            "SELECT id FROM cities WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(GeographyWriteError::NotFound("City not found".to_string()));
    }
    let assigned: Option<String> = tx
        .query_row(
            "SELECT id FROM providers WHERE tenant_id = ?1 AND city_id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    if assigned.is_some() {
        return Err(GeographyWriteError::Conflict(
            "This city is assigned to one or more providers".to_string(),
        ));
    }
    tx.execute(
        "DELETE FROM cities WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;
    let sync_val = json!({ "id": id });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "cities",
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
