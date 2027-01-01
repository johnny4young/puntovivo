//! Supplier / provider catalog reads and versioned CRUD mutations.

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

// ============================================================================
// Providers Read Repository
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDto {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub tax_id: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub address: Option<String>,
    pub city_id: Option<String>,
    pub city_name: Option<String>,
    pub department_name: Option<String>,
    pub country_name: Option<String>,
    pub contact_name: Option<String>,
    pub is_active: Option<bool>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderListItem {
    #[serde(flatten)]
    pub base: ProviderDto,
    pub assigned_category_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListProvidersResult {
    pub items: Vec<ProviderListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone)]
pub struct ListProvidersInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

const PROVIDER_SELECT: &str = "
    SELECT p.id, p.tenant_id, p.name, p.tax_id, p.phone, p.email, p.address,
           p.city_id, c.name, d.name, co.name, p.contact_name, p.is_active,
           p.version, p.created_at, p.updated_at
    FROM providers p
    LEFT JOIN cities c ON p.city_id = c.id
    LEFT JOIN departments d ON c.department_id = d.id
    LEFT JOIN countries co ON d.country_id = co.id
";

fn map_provider_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderDto> {
    let active_raw: Option<i64> = r.get(12)?;
    Ok(ProviderDto {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        tax_id: r.get(3)?,
        phone: r.get(4)?,
        email: r.get(5)?,
        address: r.get(6)?,
        city_id: r.get(7)?,
        city_name: r.get(8)?,
        department_name: r.get(9)?,
        country_name: r.get(10)?,
        contact_name: r.get(11)?,
        is_active: active_raw.map(|v| v != 0),
        version: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
    })
}

pub fn list_providers(
    conn: &Connection,
    tenant_id: &str,
    input: &ListProvidersInput,
) -> Result<ListProvidersResult, DbError> {
    let mut conds = vec!["p.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push(
            "(p.name LIKE ? OR p.email LIKE ? OR p.phone LIKE ? OR p.contact_name LIKE ?)"
                .to_string(),
        );
        for _ in 0..4 {
            vals.push(SqlValue::Text(pat.clone()));
        }
    }
    if let Some(active) = input.is_active {
        conds.push("p.is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!(
        "SELECT COUNT(*) FROM providers p
         LEFT JOIN cities c ON p.city_id = c.id
         LEFT JOIN departments d ON c.department_id = d.id
         LEFT JOIN countries co ON d.country_id = co.id
         WHERE {where_sql}"
    );
    let total_items: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (input.page - 1) * input.per_page;
    let mut page_vals = vals;
    page_vals.push(SqlValue::Integer(input.per_page));
    page_vals.push(SqlValue::Integer(offset));

    let list_sql = format!("{PROVIDER_SELECT} WHERE {where_sql} LIMIT ? OFFSET ?");
    let mut stmt = conn.prepare(&list_sql)?;
    let rows: Vec<ProviderDto> = stmt
        .query_map(rusqlite::params_from_iter(page_vals), map_provider_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let mut counts: HashMap<String, i64> = HashMap::new();
    if !rows.is_empty() {
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let ids_json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
        let mut cstmt = conn.prepare_cached(
            "SELECT provider_id, COUNT(*)
             FROM category_x_provider
             WHERE tenant_id = ?1 AND provider_id IN (SELECT value FROM json_each(?2))
             GROUP BY provider_id",
        )?;
        let pairs = cstmt
            .query_map(params![tenant_id, ids_json], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (pid, cnt) in pairs {
            counts.insert(pid, cnt);
        }
    }

    let items = rows
        .into_iter()
        .map(|base| {
            let cnt = counts.get(&base.id).copied().unwrap_or(0);
            ProviderListItem {
                base,
                assigned_category_count: cnt,
            }
        })
        .collect();

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListProvidersResult {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

pub fn get_provider_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<ProviderDto>, DbError> {
    let sql = format!("{PROVIDER_SELECT} WHERE p.id = ?1 AND p.tenant_id = ?2 LIMIT 1");
    let mut stmt = conn.prepare_cached(&sql)?;
    Ok(stmt
        .query_row(params![id, tenant_id], map_provider_row)
        .optional()?)
}

pub fn search_providers(
    conn: &Connection,
    tenant_id: &str,
    q: &str,
    limit: i64,
) -> Result<Vec<ProviderDto>, DbError> {
    let pat = format!("%{q}%");
    let sql = format!(
        "{PROVIDER_SELECT}
         WHERE p.tenant_id = ?1
           AND (p.name LIKE ?2 OR p.email LIKE ?2 OR p.phone LIKE ?2
                OR p.tax_id LIKE ?2 OR p.contact_name LIKE ?2
                OR c.name LIKE ?2 OR d.name LIKE ?2 OR co.name LIKE ?2)
         LIMIT ?3"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let items = stmt
        .query_map(params![tenant_id, pat, limit], map_provider_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

// ============================================================================
// Providers CRUD (`providers.{create,update,delete}`)
// ============================================================================

#[derive(Debug)]
pub enum ProviderWriteError {
    NotFound,
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    StaleVersion {
        supplied_version: i64,
    },
    Db(DbError),
}

impl From<DbError> for ProviderWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for ProviderWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

fn ensure_city_exists(
    conn: &Connection,
    tenant_id: &str,
    city_id: Option<&str>,
) -> Result<Option<String>, ProviderWriteError> {
    let Some(cid) = city_id.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let active: Option<Option<i64>> = conn
        .query_row(
            "SELECT is_active FROM cities WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, cid],
            |r| r.get(0),
        )
        .optional()?;
    match active {
        Some(Some(0)) | None => Err(ProviderWriteError::BadRequest {
            error_code: None,
            message: "Selected city was not found or is inactive".to_string(),
            details: None,
        }),
        Some(_) => Ok(Some(cid.to_string())),
    }
}

#[derive(Debug, Clone)]
pub struct CreateProviderArgs<'a> {
    pub tenant_id: &'a str,
    pub device_id: Option<&'a str>,
    pub operation_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub name: &'a str,
    pub tax_id: Option<&'a str>,
    pub phone: Option<&'a str>,
    pub email: Option<&'a str>,
    pub address: Option<&'a str>,
    pub city_id: Option<&'a str>,
    pub contact_name: Option<&'a str>,
    pub is_active: bool,
}

pub fn create_provider_tx(
    conn: &mut Connection,
    args: &CreateProviderArgs<'_>,
) -> Result<ProviderDto, ProviderWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let created = create_provider_in_tx(&tx, args)?;
    tx.commit()?;
    Ok(created)
}

pub fn create_provider_in_tx(
    tx: &Transaction<'_>,
    args: &CreateProviderArgs<'_>,
) -> Result<ProviderDto, ProviderWriteError> {
    let resolved_city_id = ensure_city_exists(tx, args.tenant_id, args.city_id)?;
    let now = now_iso_utc();
    let id = nanoid_21();

    tx.execute(
        "INSERT INTO providers (
            id, tenant_id, name, tax_id, phone, email, address,
            city_id, contact_name, is_active, version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, ?11)",
        params![
            id,
            args.tenant_id,
            args.name,
            args.tax_id,
            args.phone,
            args.email,
            args.address,
            resolved_city_id,
            args.contact_name,
            i64::from(args.is_active),
            now,
        ],
    )?;

    let mut sync_payload = Map::new();
    sync_payload.insert("id".into(), json!(id));
    sync_payload.insert("name".into(), json!(args.name));
    if let Some(v) = args.tax_id {
        sync_payload.insert("taxId".into(), json!(v));
    }
    if let Some(v) = args.phone {
        sync_payload.insert("phone".into(), json!(v));
    }
    if let Some(v) = args.email {
        sync_payload.insert("email".into(), json!(v));
    }
    if let Some(v) = args.address {
        sync_payload.insert("address".into(), json!(v));
    }
    sync_payload.insert("cityId".into(), json!(resolved_city_id));
    if let Some(v) = args.contact_name {
        sync_payload.insert("contactName".into(), json!(v));
    }
    sync_payload.insert("isActive".into(), json!(args.is_active));

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "providers",
            entity_id: &id,
            operation: "create",
            data: &Value::Object(sync_payload),
            device_id: args.device_id,
            idempotency_key: args.idempotency_key,
            operation_id: args.operation_id,
        },
    )?;

    get_provider_by_id(tx, args.tenant_id, &id)?.ok_or(ProviderWriteError::NotFound)
}

#[derive(Debug, Clone)]
pub struct UpdateProviderArgs<'a> {
    pub tenant_id: &'a str,
    pub device_id: Option<&'a str>,
    pub operation_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub id: &'a str,
    pub version: i64,
    pub name: Option<String>,
    pub tax_id: Option<Option<String>>,
    pub phone: Option<Option<String>>,
    pub email: Option<Option<String>>,
    pub address: Option<Option<String>>,
    pub city_id: Option<Option<String>>,
    pub contact_name: Option<Option<String>>,
    pub is_active: Option<bool>,
}

pub fn update_provider_tx(
    conn: &mut Connection,
    args: &UpdateProviderArgs<'_>,
) -> Result<ProviderDto, ProviderWriteError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM providers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(ProviderWriteError::NotFound);
    }

    let resolved_city: Option<Option<String>> = match &args.city_id {
        Some(inner) => Some(ensure_city_exists(conn, args.tenant_id, inner.as_deref())?),
        None => None,
    };

    let now = now_iso_utc();
    let next_version = args.version + 1;

    let mut sets = vec!["updated_at = ?".to_string(), "version = ?".to_string()];
    let mut vals: Vec<SqlValue> =
        vec![SqlValue::Text(now.clone()), SqlValue::Integer(next_version)];
    let mut sync_data = Map::new();
    sync_data.insert("id".into(), json!(args.id));
    sync_data.insert("updatedAt".into(), json!(now));
    sync_data.insert("version".into(), json!(next_version));

    if let Some(ref name) = args.name {
        sets.push("name = ?".to_string());
        vals.push(SqlValue::Text(name.clone()));
        sync_data.insert("name".into(), json!(name));
    }
    if let Some(ref tax_id) = args.tax_id {
        sets.push("tax_id = ?".to_string());
        vals.push(match tax_id {
            Some(v) => SqlValue::Text(v.clone()),
            None => SqlValue::Null,
        });
        sync_data.insert("taxId".into(), json!(tax_id));
    }
    if let Some(ref phone) = args.phone {
        sets.push("phone = ?".to_string());
        vals.push(match phone {
            Some(v) => SqlValue::Text(v.clone()),
            None => SqlValue::Null,
        });
        sync_data.insert("phone".into(), json!(phone));
    }
    if let Some(ref email) = args.email {
        sets.push("email = ?".to_string());
        vals.push(match email {
            Some(v) => SqlValue::Text(v.clone()),
            None => SqlValue::Null,
        });
        sync_data.insert("email".into(), json!(email));
    }
    if let Some(ref address) = args.address {
        sets.push("address = ?".to_string());
        vals.push(match address {
            Some(v) => SqlValue::Text(v.clone()),
            None => SqlValue::Null,
        });
        sync_data.insert("address".into(), json!(address));
    }
    if let Some(ref cid) = resolved_city {
        sets.push("city_id = ?".to_string());
        vals.push(match cid {
            Some(v) => SqlValue::Text(v.clone()),
            None => SqlValue::Null,
        });
        sync_data.insert("cityId".into(), json!(cid));
    }
    if let Some(ref contact_name) = args.contact_name {
        sets.push("contact_name = ?".to_string());
        vals.push(match contact_name {
            Some(v) => SqlValue::Text(v.clone()),
            None => SqlValue::Null,
        });
        sync_data.insert("contactName".into(), json!(contact_name));
    }
    if let Some(active) = args.is_active {
        sets.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
        sync_data.insert("isActive".into(), json!(active));
    }

    vals.push(SqlValue::Text(args.id.to_string()));
    vals.push(SqlValue::Text(args.tenant_id.to_string()));
    vals.push(SqlValue::Integer(args.version));

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        &format!(
            "UPDATE providers SET {} WHERE id = ? AND tenant_id = ? AND version = ?",
            sets.join(", ")
        ),
        params_from_iter(vals.iter()),
    )?;
    if changed == 0 {
        return Err(ProviderWriteError::StaleVersion {
            supplied_version: args.version,
        });
    }

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "providers",
            entity_id: args.id,
            operation: "update",
            data: &Value::Object(sync_data),
            device_id: args.device_id,
            idempotency_key: args.idempotency_key,
            operation_id: args.operation_id,
        },
    )?;

    let updated =
        get_provider_by_id(&tx, args.tenant_id, args.id)?.ok_or(ProviderWriteError::NotFound)?;
    tx.commit()?;
    Ok(updated)
}

pub fn delete_provider_tx(
    conn: &mut Connection,
    tenant_id: &str,
    id: &str,
    device_id: Option<&str>,
    operation_id: Option<&str>,
    idempotency_key: Option<&str>,
) -> Result<(), ProviderWriteError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM providers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(ProviderWriteError::NotFound);
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let cat_count: i64 = tx.query_row(
        "SELECT count(*) FROM category_x_provider WHERE tenant_id = ?1 AND provider_id = ?2",
        params![tenant_id, id],
        |r| r.get(0),
    )?;
    if cat_count > 0 {
        return Err(ProviderWriteError::BadRequest {
            error_code: None,
            message: "Provider has assigned categories. Remove them before deleting the provider."
                .to_string(),
            details: None,
        });
    }

    let inv_count: i64 = tx.query_row(
        "SELECT count(*) FROM provider_payable_invoices WHERE tenant_id = ?1 AND provider_id = ?2",
        params![tenant_id, id],
        |r| r.get(0),
    )?;
    let pay_count: i64 = tx.query_row(
        "SELECT count(*) FROM provider_payable_payments WHERE tenant_id = ?1 AND provider_id = ?2",
        params![tenant_id, id],
        |r| r.get(0),
    )?;
    let cred_count: i64 = tx.query_row(
        "SELECT count(*) FROM provider_payable_credits WHERE tenant_id = ?1 AND provider_id = ?2",
        params![tenant_id, id],
        |r| r.get(0),
    )?;
    if inv_count + pay_count + cred_count > 0 {
        return Err(ProviderWriteError::BadRequest {
            error_code: Some("PROVIDER_HAS_PAYABLE_HISTORY"),
            message: "Provider has supplier payable history and cannot be deleted".to_string(),
            details: Some(json!({ "providerId": id })),
        });
    }

    let deleted = tx.execute(
        "DELETE FROM providers WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;
    if deleted == 0 {
        return Err(ProviderWriteError::NotFound);
    }

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "providers",
            entity_id: id,
            operation: "delete",
            data: &json!({ "id": id }),
            device_id,
            idempotency_key,
            operation_id,
        },
    )?;

    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCategoryAssignmentItem {
    pub id: String,
    pub category_id: String,
    pub name: String,
    pub description: Option<String>,
    pub parent_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCategoryAssignmentsResponse {
    pub items: Vec<ProviderCategoryAssignmentItem>,
    pub provider_id: String,
    pub category_ids: Vec<String>,
}

pub fn list_provider_category_assignments(
    conn: &Connection,
    tenant_id: &str,
    provider_id: &str,
) -> Result<ProviderCategoryAssignmentsResponse, ProviderWriteError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM providers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![provider_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(ProviderWriteError::NotFound);
    }

    let mut stmt = conn.prepare_cached(
        "SELECT cxp.id, cxp.category_id, c.name, c.description, c.parent_id,
                cxp.created_at, cxp.updated_at
         FROM category_x_provider cxp
         INNER JOIN categories c ON cxp.category_id = c.id
         WHERE cxp.tenant_id = ?1 AND cxp.provider_id = ?2
         ORDER BY c.name ASC",
    )?;
    let items: Vec<ProviderCategoryAssignmentItem> = stmt
        .query_map(params![tenant_id, provider_id], |r| {
            Ok(ProviderCategoryAssignmentItem {
                id: r.get(0)?,
                category_id: r.get(1)?,
                name: r.get(2)?,
                description: r.get(3)?,
                parent_id: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let category_ids = items.iter().map(|item| item.category_id.clone()).collect();
    Ok(ProviderCategoryAssignmentsResponse {
        items,
        provider_id: provider_id.to_string(),
        category_ids,
    })
}

pub fn replace_provider_category_assignments_tx(
    conn: &mut Connection,
    tenant_id: &str,
    provider_id: &str,
    raw_category_ids: &[String],
    device_id: Option<&str>,
    operation_id: Option<&str>,
    idempotency_key: Option<&str>,
) -> Result<Vec<String>, ProviderWriteError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM providers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![provider_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(ProviderWriteError::NotFound);
    }

    let mut seen = std::collections::HashSet::with_capacity(raw_category_ids.len());
    let mut unique_ids = Vec::with_capacity(raw_category_ids.len());
    for cid in raw_category_ids {
        if seen.insert(cid.as_str()) {
            unique_ids.push(cid.clone());
        }
    }

    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if !unique_ids.is_empty() {
        let placeholders = std::iter::repeat_n("?", unique_ids.len())
            .collect::<Vec<_>>()
            .join(", ");
        let mut vals = Vec::with_capacity(unique_ids.len() + 1);
        vals.push(SqlValue::Text(tenant_id.to_string()));
        for cid in &unique_ids {
            vals.push(SqlValue::Text(cid.clone()));
        }
        let available: i64 = tx.query_row(
            &format!(
                "SELECT count(*) FROM categories WHERE tenant_id = ? AND id IN ({placeholders})"
            ),
            params_from_iter(vals.iter()),
            |r| r.get(0),
        )?;
        if available as usize != unique_ids.len() {
            return Err(ProviderWriteError::BadRequest {
                error_code: None,
                message: "One or more selected categories were not found".to_string(),
                details: None,
            });
        }
    }

    let existing: Vec<(String, String)> = {
        let mut stmt = tx.prepare_cached(
            "SELECT id, category_id FROM category_x_provider
             WHERE tenant_id = ?1 AND provider_id = ?2",
        )?;
        stmt.query_map(params![tenant_id, provider_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let existing_cat_ids: std::collections::HashSet<&str> =
        existing.iter().map(|(_, cid)| cid.as_str()).collect();
    let next_cat_ids: std::collections::HashSet<&str> =
        unique_ids.iter().map(String::as_str).collect();

    for (assignment_id, category_id) in &existing {
        if !next_cat_ids.contains(category_id.as_str()) {
            tx.execute(
                "DELETE FROM category_x_provider WHERE id = ?1",
                params![assignment_id],
            )?;
            enqueue_sync_in_tx(
                &tx,
                &EnqueueSyncArgs {
                    tenant_id,
                    entity_type: "category_x_provider",
                    entity_id: assignment_id,
                    operation: "delete",
                    data: &json!({
                        "id": assignment_id,
                        "providerId": provider_id,
                        "categoryId": category_id,
                    }),
                    device_id,
                    idempotency_key,
                    operation_id,
                },
            )?;
        }
    }

    for category_id in &unique_ids {
        if !existing_cat_ids.contains(category_id.as_str()) {
            let assignment_id = nanoid_21();
            tx.execute(
                "INSERT INTO category_x_provider (
                    id, tenant_id, provider_id, category_id, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![assignment_id, tenant_id, provider_id, category_id, now],
            )?;
            enqueue_sync_in_tx(
                &tx,
                &EnqueueSyncArgs {
                    tenant_id,
                    entity_type: "category_x_provider",
                    entity_id: &assignment_id,
                    operation: "create",
                    data: &json!({
                        "id": assignment_id,
                        "providerId": provider_id,
                        "categoryId": category_id,
                    }),
                    device_id,
                    idempotency_key,
                    operation_id,
                },
            )?;
        }
    }

    tx.commit()?;
    Ok(unique_ids)
}
