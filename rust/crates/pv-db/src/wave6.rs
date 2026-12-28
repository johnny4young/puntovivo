//! Wave 6 providers mutations and purchasing/orders read repositories:
//! - `providers.{create,update,delete}`
//! - `purchases.{list,getById}`
//! - `orders.{list,getById}`

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::money::round_money;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::wave3::{ProviderDto, get_provider_by_id};
use crate::wave5::round_quantity;
use crate::{DbError, nanoid_21, now_iso_utc};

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
    let resolved_city_id = ensure_city_exists(conn, args.tenant_id, args.city_id)?;
    let now = now_iso_utc();
    let id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        &tx,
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

    tx.commit()?;

    get_provider_by_id(conn, args.tenant_id, &id)?.ok_or(ProviderWriteError::NotFound)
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

// ============================================================================
// Purchases Reads (`purchases.{list,getById}`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ListPurchasesInput {
    pub page: i64,
    pub per_page: i64,
    pub provider_id: Option<String>,
    pub status: Option<String>,
    pub from_date: Option<String>,
    pub to_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseListItem {
    pub id: String,
    pub tenant_id: String,
    pub purchase_number: String,
    pub provider_id: String,
    pub provider_name: String,
    pub order_id: Option<String>,
    pub source_order_number: Option<String>,
    pub site_id: String,
    pub site_name: String,
    pub status: String,
    pub subtotal: f64,
    pub total: f64,
    pub notes: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub returned_amount: f64,
    pub returned_at: Option<String>,
    pub latest_return_reason: Option<String>,
    pub latest_return_created_by_name: Option<String>,
    pub return_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPurchasesResponse {
    pub items: Vec<PurchaseListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

fn append_purchases_where(
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListPurchasesInput,
    params_out: &mut Vec<SqlValue>,
) -> String {
    params_out.push(SqlValue::Text(tenant_id.to_string()));
    let mut clauses = vec![format!("p.tenant_id = ?{}", params_out.len())];
    if let Some(site_id) = paired_site_id {
        params_out.push(SqlValue::Text(site_id.to_string()));
        clauses.push(format!("p.site_id = ?{}", params_out.len()));
    }
    if let Some(ref prov_id) = input.provider_id {
        params_out.push(SqlValue::Text(prov_id.clone()));
        clauses.push(format!("p.provider_id = ?{}", params_out.len()));
    }
    if let Some(ref status) = input.status {
        params_out.push(SqlValue::Text(status.clone()));
        clauses.push(format!("p.status = ?{}", params_out.len()));
    }
    if let Some(ref from) = input.from_date {
        params_out.push(SqlValue::Text(from.clone()));
        clauses.push(format!("p.created_at >= ?{}", params_out.len()));
    }
    if let Some(ref to) = input.to_date {
        params_out.push(SqlValue::Text(to.clone()));
        clauses.push(format!("p.created_at <= ?{}", params_out.len()));
    }
    clauses.join(" AND ")
}

fn placeholders_from(start: usize, count: usize) -> String {
    (0..count)
        .map(|i| format!("?{}", start + i))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn list_purchases(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListPurchasesInput,
) -> Result<ListPurchasesResponse, DbError> {
    let offset = (input.page - 1) * input.per_page;

    let mut item_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    let where_items = append_purchases_where(tenant_id, paired_site_id, input, &mut item_params);
    item_params.push(SqlValue::Integer(input.per_page));
    let lim_idx = item_params.len();
    item_params.push(SqlValue::Integer(offset));
    let off_idx = item_params.len();

    let mut stmt = conn.prepare(&format!(
        "SELECT
            p.id, p.tenant_id, p.purchase_number, p.provider_id, pr.name,
            p.order_id, o.order_number, p.site_id, s.name, p.status,
            p.subtotal, p.total, p.notes, p.created_by,
            p.sync_status, p.sync_version, p.created_at, p.updated_at
         FROM purchases p
         INNER JOIN providers pr ON p.provider_id = pr.id AND pr.tenant_id = ?1
         LEFT JOIN orders o ON p.order_id = o.id AND o.tenant_id = ?1
         INNER JOIN sites s ON p.site_id = s.id AND s.tenant_id = ?1
         WHERE {where_items}
         ORDER BY p.created_at DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;

    let mut items: Vec<PurchaseListItem> = stmt
        .query_map(params_from_iter(item_params.iter()), |r| {
            Ok(PurchaseListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                purchase_number: r.get(2)?,
                provider_id: r.get(3)?,
                provider_name: r.get(4)?,
                order_id: r.get(5)?,
                source_order_number: r.get(6)?,
                site_id: r.get(7)?,
                site_name: r.get(8)?,
                status: r.get(9)?,
                subtotal: r.get(10)?,
                total: r.get(11)?,
                notes: r.get(12)?,
                created_by: r.get(13)?,
                sync_status: r.get(14)?,
                sync_version: r.get(15)?,
                created_at: r.get(16)?,
                updated_at: r.get(17)?,
                returned_amount: 0.0,
                returned_at: None,
                latest_return_reason: None,
                latest_return_created_by_name: None,
                return_count: 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut count_params = Vec::new();
    let where_count = append_purchases_where(tenant_id, paired_site_id, input, &mut count_params);
    let total_items: i64 = conn.query_row(
        &format!("SELECT count(*) FROM purchases p WHERE {where_count}"),
        params_from_iter(count_params.iter()),
        |r| r.get(0),
    )?;

    if !items.is_empty() {
        let mut ret_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        let in_clause = placeholders_from(2, items.len());
        for item in &items {
            ret_params.push(SqlValue::Text(item.id.clone()));
        }
        let mut ret_stmt = conn.prepare(&format!(
            "SELECT pr.purchase_id, pr.return_amount, pr.reason, u.name, pr.created_at
             FROM purchase_returns pr
             LEFT JOIN users u ON pr.created_by = u.id AND u.tenant_id = ?1
             WHERE pr.tenant_id = ?1 AND pr.purchase_id IN ({in_clause})
             ORDER BY pr.created_at DESC"
        ))?;

        struct RetSummary {
            returned_amount: f64,
            returned_at: Option<String>,
            latest_return_reason: Option<String>,
            latest_return_created_by_name: Option<String>,
            return_count: i64,
        }
        let mut map: HashMap<String, RetSummary> = HashMap::new();
        let rows = ret_stmt.query_map(params_from_iter(ret_params.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rows {
            let (pid, amount, reason, created_by_name, created_at) = row?;
            if let Some(entry) = map.get_mut(&pid) {
                entry.returned_amount = round_money(entry.returned_amount + amount);
                entry.return_count += 1;
            } else {
                map.insert(
                    pid,
                    RetSummary {
                        returned_amount: amount,
                        returned_at: Some(created_at),
                        latest_return_reason: reason,
                        latest_return_created_by_name: created_by_name,
                        return_count: 1,
                    },
                );
            }
        }
        for item in &mut items {
            if let Some(s) = map.get(&item.id) {
                item.returned_amount = s.returned_amount;
                item.returned_at = s.returned_at.clone();
                item.latest_return_reason = s.latest_return_reason.clone();
                item.latest_return_created_by_name = s.latest_return_created_by_name.clone();
                item.return_count = s.return_count;
            }
        }
    }

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListPurchasesResponse {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseDocumentMeta {
    pub file_name: Option<String>,
    pub mime_type: String,
    pub size_bytes: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseItemSerialDto {
    pub id: String,
    pub source_purchase_item_id: Option<String>,
    pub serial_number: String,
    pub status: String,
    pub current_site_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseItemLotDto {
    pub id: String,
    pub purchase_item_id: String,
    pub inventory_lot_id: String,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub base_quantity: f64,
    pub unit_cost: f64,
    pub current_on_hand: f64,
    pub current_status: String,
    pub returned_base_quantity: f64,
    pub remaining_base_quantity: f64,
    pub available_base_quantity: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseItemDetailDto {
    pub id: String,
    pub purchase_id: String,
    pub product_id: String,
    pub source_order_item_id: Option<String>,
    pub product_name: String,
    pub product_sku: String,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub quantity: f64,
    pub unit_id: String,
    pub unit_equivalence: f64,
    pub unit_name: String,
    pub unit_abbreviation: String,
    pub cost_per_unit: f64,
    pub base_unit_cost: f64,
    pub total: f64,
    pub serials: Vec<PurchaseItemSerialDto>,
    pub lots: Vec<PurchaseItemLotDto>,
    pub returned_quantity: f64,
    pub remaining_quantity: f64,
    pub returnable_quantity: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseReturnItemLotDto {
    pub id: String,
    pub purchase_return_item_id: String,
    pub purchase_item_lot_id: String,
    pub inventory_lot_id: String,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub base_quantity: f64,
    pub unit_cost: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseReturnItemDto {
    pub id: String,
    pub purchase_return_id: String,
    pub purchase_item_id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub quantity: f64,
    pub unit_id: String,
    pub unit_equivalence: f64,
    pub unit_name: String,
    pub unit_abbreviation: String,
    pub cost_per_unit: f64,
    pub base_unit_cost: f64,
    pub total: f64,
    pub lots: Vec<PurchaseReturnItemLotDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseReturnDetailDto {
    pub id: String,
    pub purchase_id: String,
    pub return_amount: f64,
    pub reason: Option<String>,
    pub created_by: String,
    pub created_by_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub items: Vec<PurchaseReturnItemDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseDetailRecord {
    pub id: String,
    pub tenant_id: String,
    pub purchase_number: String,
    pub provider_id: String,
    pub provider_name: String,
    pub order_id: Option<String>,
    pub source_order_number: Option<String>,
    pub site_id: String,
    pub site_name: String,
    pub status: String,
    pub subtotal: f64,
    pub total: f64,
    pub notes: Option<String>,
    pub document_type: Option<String>,
    pub document_number: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub document: Option<PurchaseDocumentMeta>,
    pub returned_amount: f64,
    pub returned_at: Option<String>,
    pub latest_return_reason: Option<String>,
    pub latest_return_created_by_name: Option<String>,
    pub return_count: i64,
    pub returns: Vec<PurchaseReturnDetailDto>,
    pub items: Vec<PurchaseItemDetailDto>,
}

pub fn get_purchase_record(
    conn: &Connection,
    tenant_id: &str,
    purchase_id: &str,
) -> Result<Option<PurchaseDetailRecord>, DbError> {
    struct Header {
        id: String,
        tenant_id: String,
        purchase_number: String,
        provider_id: String,
        provider_name: String,
        order_id: Option<String>,
        source_order_number: Option<String>,
        site_id: String,
        site_name: String,
        status: String,
        subtotal: f64,
        total: f64,
        notes: Option<String>,
        document_type: Option<String>,
        document_number: Option<String>,
        created_by: String,
        sync_status: Option<String>,
        sync_version: Option<i64>,
        created_at: String,
        updated_at: String,
    }
    let header = conn
        .query_row(
            "SELECT
                p.id, p.tenant_id, p.purchase_number, p.provider_id, pr.name,
                p.order_id, o.order_number, p.site_id, s.name, p.status,
                p.subtotal, p.total, p.notes, p.document_type, p.document_number,
                p.created_by, p.sync_status, p.sync_version, p.created_at, p.updated_at
             FROM purchases p
             INNER JOIN providers pr ON p.provider_id = pr.id AND pr.tenant_id = ?2
             LEFT JOIN orders o ON p.order_id = o.id AND o.tenant_id = ?2
             INNER JOIN sites s ON p.site_id = s.id AND s.tenant_id = ?2
             WHERE p.id = ?1 AND p.tenant_id = ?2
             LIMIT 1",
            params![purchase_id, tenant_id],
            |r| {
                Ok(Header {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    purchase_number: r.get(2)?,
                    provider_id: r.get(3)?,
                    provider_name: r.get(4)?,
                    order_id: r.get(5)?,
                    source_order_number: r.get(6)?,
                    site_id: r.get(7)?,
                    site_name: r.get(8)?,
                    status: r.get(9)?,
                    subtotal: r.get(10)?,
                    total: r.get(11)?,
                    notes: r.get(12)?,
                    document_type: r.get(13)?,
                    document_number: r.get(14)?,
                    created_by: r.get(15)?,
                    sync_status: r.get(16)?,
                    sync_version: r.get(17)?,
                    created_at: r.get(18)?,
                    updated_at: r.get(19)?,
                })
            },
        )
        .optional()?;

    let Some(header) = header else {
        return Ok(None);
    };

    let document = conn
        .query_row(
            "SELECT file_name, mime_type, size_bytes, created_at
             FROM purchase_documents
             WHERE tenant_id = ?1 AND purchase_id = ?2
             LIMIT 1",
            params![tenant_id, purchase_id],
            |r| {
                Ok(PurchaseDocumentMeta {
                    file_name: r.get(0)?,
                    mime_type: r.get(1)?,
                    size_bytes: r.get(2)?,
                    created_at: r.get(3)?,
                })
            },
        )
        .optional()?;

    struct RawItem {
        id: String,
        purchase_id: String,
        product_id: String,
        source_order_item_id: Option<String>,
        product_name: String,
        product_sku: String,
        catalog_type: String,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        unit_name: String,
        unit_abbreviation: String,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
    }
    let mut item_stmt = conn.prepare(
        "SELECT
            pi.id, pi.purchase_id, pi.product_id, pi.source_order_item_id,
            p.name, p.sku, p.catalog_type, p.tracks_stock, p.tracks_lots, p.tracks_serials,
            pi.quantity, pi.unit_id, pi.unit_equivalence, u.name, u.abbreviation,
            pi.cost_per_unit, pi.base_unit_cost, pi.total
         FROM purchase_items pi
         INNER JOIN products p ON pi.product_id = p.id AND p.tenant_id = ?1
         INNER JOIN units u ON pi.unit_id = u.id AND u.tenant_id = ?1
         WHERE pi.purchase_id = ?2",
    )?;
    let raw_items: Vec<RawItem> = item_stmt
        .query_map(params![tenant_id, purchase_id], |r| {
            Ok(RawItem {
                id: r.get(0)?,
                purchase_id: r.get(1)?,
                product_id: r.get(2)?,
                source_order_item_id: r.get(3)?,
                product_name: r.get(4)?,
                product_sku: r.get(5)?,
                catalog_type: r.get(6)?,
                tracks_stock: r.get::<_, i64>(7)? != 0,
                tracks_lots: r.get::<_, i64>(8)? != 0,
                tracks_serials: r.get::<_, i64>(9)? != 0,
                quantity: r.get(10)?,
                unit_id: r.get(11)?,
                unit_equivalence: r.get(12)?,
                unit_name: r.get(13)?,
                unit_abbreviation: r.get(14)?,
                cost_per_unit: r.get(15)?,
                base_unit_cost: r.get(16)?,
                total: r.get(17)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut serials_by_item: HashMap<String, Vec<PurchaseItemSerialDto>> = HashMap::new();
    let mut site_on_hand_by_product: HashMap<String, f64> = HashMap::new();
    struct RawLot {
        id: String,
        purchase_item_id: String,
        inventory_lot_id: String,
        lot_number: String,
        expires_at: Option<String>,
        base_quantity: f64,
        unit_cost: f64,
        total_cost_cents: Option<i64>,
        current_product_id: String,
        current_site_id: String,
        current_lot_number: String,
        current_expires_at: Option<String>,
        current_on_hand: f64,
        current_status: String,
        current_unit_cost: f64,
    }
    let mut lots_by_item: HashMap<String, Vec<RawLot>> = HashMap::new();

    if !raw_items.is_empty() {
        let item_ids: Vec<String> = raw_items.iter().map(|i| i.id.clone()).collect();
        let prod_ids: Vec<String> = raw_items
            .iter()
            .map(|i| i.product_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        // Serials
        let mut s_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        let s_in = placeholders_from(2, item_ids.len());
        for iid in &item_ids {
            s_params.push(SqlValue::Text(iid.clone()));
        }
        let mut s_stmt = conn.prepare(&format!(
            "SELECT ps.id, ps.source_purchase_item_id, ps.serial_number, ps.status, ps.current_site_id
             FROM product_serials ps
             INNER JOIN purchase_items pi
               ON ps.source_purchase_item_id = pi.id AND ps.product_id = pi.product_id
             WHERE ps.tenant_id = ?1 AND ps.source_purchase_item_id IN ({s_in})
             ORDER BY ps.serial_number ASC"
        ))?;
        for row in s_stmt.query_map(params_from_iter(s_params.iter()), |r| {
            Ok(PurchaseItemSerialDto {
                id: r.get(0)?,
                source_purchase_item_id: r.get(1)?,
                serial_number: r.get(2)?,
                status: r.get(3)?,
                current_site_id: r.get(4)?,
            })
        })? {
            let s = row?;
            if let Some(ref spi) = s.source_purchase_item_id {
                serials_by_item.entry(spi.clone()).or_default().push(s);
            }
        }

        // Site balances
        let mut b_params: Vec<SqlValue> = vec![
            SqlValue::Text(tenant_id.to_string()),
            SqlValue::Text(header.site_id.clone()),
        ];
        let b_in = placeholders_from(3, prod_ids.len());
        for pid in &prod_ids {
            b_params.push(SqlValue::Text(pid.clone()));
        }
        let mut b_stmt = conn.prepare(&format!(
            "SELECT product_id, on_hand FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id IN ({b_in})"
        ))?;
        for row in b_stmt.query_map(params_from_iter(b_params.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
        })? {
            let (pid, on_hand) = row?;
            site_on_hand_by_product.insert(pid, on_hand);
        }

        // Purchase item lots
        let mut l_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        let l_in = placeholders_from(2, item_ids.len());
        for iid in &item_ids {
            l_params.push(SqlValue::Text(iid.clone()));
        }
        let mut l_stmt = conn.prepare(&format!(
            "SELECT
                pil.id, pil.purchase_item_id, pil.inventory_lot_id,
                pil.lot_number_snapshot, pil.expires_at_snapshot,
                pil.base_quantity, pil.unit_cost, pil.total_cost_cents,
                il.product_id, il.site_id, il.lot_number, il.expires_at,
                il.on_hand, il.status, il.unit_cost
             FROM purchase_item_lots pil
             INNER JOIN inventory_lots il ON pil.inventory_lot_id = il.id AND il.tenant_id = ?1
             WHERE pil.tenant_id = ?1 AND pil.purchase_item_id IN ({l_in})
             ORDER BY pil.lot_number_snapshot ASC"
        ))?;
        for row in l_stmt.query_map(params_from_iter(l_params.iter()), |r| {
            Ok(RawLot {
                id: r.get(0)?,
                purchase_item_id: r.get(1)?,
                inventory_lot_id: r.get(2)?,
                lot_number: r.get(3)?,
                expires_at: r.get(4)?,
                base_quantity: r.get(5)?,
                unit_cost: r.get(6)?,
                total_cost_cents: r.get(7)?,
                current_product_id: r.get(8)?,
                current_site_id: r.get(9)?,
                current_lot_number: r.get(10)?,
                current_expires_at: r.get(11)?,
                current_on_hand: r.get(12)?,
                current_status: r.get(13)?,
                current_unit_cost: r.get(14)?,
            })
        })? {
            let l = row?;
            lots_by_item
                .entry(l.purchase_item_id.clone())
                .or_default()
                .push(l);
        }
    }

    // Purchase returns + return items + return lots
    let mut ret_stmt = conn.prepare(
        "SELECT pr.id, pr.purchase_id, pr.return_amount, pr.reason,
                pr.created_by, u.name, pr.created_at, pr.updated_at
         FROM purchase_returns pr
         LEFT JOIN users u ON pr.created_by = u.id AND u.tenant_id = ?1
         WHERE pr.tenant_id = ?1 AND pr.purchase_id = ?2
         ORDER BY pr.created_at DESC",
    )?;
    let mut returns: Vec<PurchaseReturnDetailDto> = ret_stmt
        .query_map(params![tenant_id, purchase_id], |r| {
            Ok(PurchaseReturnDetailDto {
                id: r.get(0)?,
                purchase_id: r.get(1)?,
                return_amount: r.get(2)?,
                reason: r.get(3)?,
                created_by: r.get(4)?,
                created_by_name: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
                items: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut ri_stmt = conn.prepare(
        "SELECT
            pri.id, pri.purchase_return_id, pri.purchase_item_id, pri.product_id,
            p.name, p.sku, pri.quantity, pri.unit_id, pri.unit_equivalence,
            u.name, u.abbreviation, pri.cost_per_unit, pri.base_unit_cost, pri.total
         FROM purchase_return_items pri
         INNER JOIN purchase_returns pr ON pri.purchase_return_id = pr.id AND pr.tenant_id = ?1
         INNER JOIN products p ON pri.product_id = p.id AND p.tenant_id = ?1
         INNER JOIN units u ON pri.unit_id = u.id AND u.tenant_id = ?1
         WHERE pr.tenant_id = ?1 AND pr.purchase_id = ?2",
    )?;
    let raw_return_items: Vec<PurchaseReturnItemDto> = ri_stmt
        .query_map(params![tenant_id, purchase_id], |r| {
            Ok(PurchaseReturnItemDto {
                id: r.get(0)?,
                purchase_return_id: r.get(1)?,
                purchase_item_id: r.get(2)?,
                product_id: r.get(3)?,
                product_name: r.get(4)?,
                product_sku: r.get(5)?,
                quantity: r.get(6)?,
                unit_id: r.get(7)?,
                unit_equivalence: r.get(8)?,
                unit_name: r.get(9)?,
                unit_abbreviation: r.get(10)?,
                cost_per_unit: r.get(11)?,
                base_unit_cost: r.get(12)?,
                total: r.get(13)?,
                lots: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut returned_base_by_purchase_lot: HashMap<String, f64> = HashMap::new();
    let mut return_lots_by_return_item: HashMap<String, Vec<PurchaseReturnItemLotDto>> =
        HashMap::new();
    if !raw_return_items.is_empty() {
        let mut rl_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        let rl_in = placeholders_from(2, raw_return_items.len());
        for ri in &raw_return_items {
            rl_params.push(SqlValue::Text(ri.id.clone()));
        }
        let mut rl_stmt = conn.prepare(&format!(
            "SELECT
                pril.id, pril.purchase_return_item_id, pril.purchase_item_lot_id,
                pril.inventory_lot_id, pil.lot_number_snapshot, pil.expires_at_snapshot,
                pril.base_quantity, pril.unit_cost
             FROM purchase_return_item_lots pril
             INNER JOIN purchase_item_lots pil
               ON pril.purchase_item_lot_id = pil.id AND pil.tenant_id = ?1
             WHERE pril.tenant_id = ?1 AND pril.purchase_return_item_id IN ({rl_in})"
        ))?;
        for row in rl_stmt.query_map(params_from_iter(rl_params.iter()), |r| {
            Ok(PurchaseReturnItemLotDto {
                id: r.get(0)?,
                purchase_return_item_id: r.get(1)?,
                purchase_item_lot_id: r.get(2)?,
                inventory_lot_id: r.get(3)?,
                lot_number: r.get(4)?,
                expires_at: r.get(5)?,
                base_quantity: r.get(6)?,
                unit_cost: r.get(7)?,
            })
        })? {
            let rl = row?;
            let entry = returned_base_by_purchase_lot
                .entry(rl.purchase_item_lot_id.clone())
                .or_insert(0.0);
            *entry = round_quantity(*entry + rl.base_quantity, 12);
            return_lots_by_return_item
                .entry(rl.purchase_return_item_id.clone())
                .or_default()
                .push(rl);
        }
    }

    let mut returned_qty_by_item: HashMap<String, f64> = HashMap::new();
    let mut return_items_by_return: HashMap<String, Vec<PurchaseReturnItemDto>> = HashMap::new();
    for mut ri in raw_return_items {
        let entry = returned_qty_by_item
            .entry(ri.purchase_item_id.clone())
            .or_insert(0.0);
        *entry = round_quantity(*entry + ri.quantity, 12);
        ri.lots = return_lots_by_return_item
            .remove(&ri.id)
            .unwrap_or_default();
        return_items_by_return
            .entry(ri.purchase_return_id.clone())
            .or_default()
            .push(ri);
    }

    for ret in &mut returns {
        ret.items = return_items_by_return.remove(&ret.id).unwrap_or_default();
    }

    let returned_amount = returns
        .iter()
        .fold(0.0, |sum, r| round_money(sum + r.return_amount));
    let returned_at = returns.first().map(|r| r.created_at.clone());
    let latest_return_reason = returns.first().and_then(|r| r.reason.clone());
    let latest_return_created_by_name = returns.first().and_then(|r| r.created_by_name.clone());
    let return_count = returns.len() as i64;

    let items: Vec<PurchaseItemDetailDto> = raw_items
        .into_iter()
        .map(|item| {
            let returned_quantity = returned_qty_by_item.get(&item.id).copied().unwrap_or(0.0);
            let remaining_quantity = round_quantity(item.quantity - returned_quantity, 12).max(0.0);
            let serials = serials_by_item.remove(&item.id).unwrap_or_default();
            let raw_lots = lots_by_item.remove(&item.id).unwrap_or_default();

            let mut pre_lots: Vec<PurchaseItemLotDto> = raw_lots
                .into_iter()
                .map(|lot| {
                    let returned_base_quantity = returned_base_by_purchase_lot
                        .get(&lot.id)
                        .copied()
                        .unwrap_or(0.0);
                    let remaining_base_quantity =
                        round_quantity(lot.base_quantity - returned_base_quantity, 12).max(0.0);
                    let has_exact_cost = lot.total_cost_cents.is_some_and(|c| c >= 0);
                    let current_identity_matches = lot.current_product_id == item.product_id
                        && lot.current_site_id == header.site_id
                        && lot.current_lot_number == lot.lot_number
                        && lot.current_expires_at == lot.expires_at
                        && (has_exact_cost
                            || round_money(lot.current_unit_cost) == round_money(lot.unit_cost));
                    let available_base_quantity = round_quantity(
                        if current_identity_matches {
                            remaining_base_quantity.min(lot.current_on_hand).max(0.0)
                        } else {
                            0.0
                        },
                        12,
                    );
                    PurchaseItemLotDto {
                        id: lot.id,
                        purchase_item_id: lot.purchase_item_id,
                        inventory_lot_id: lot.inventory_lot_id,
                        lot_number: lot.lot_number,
                        expires_at: lot.expires_at,
                        base_quantity: lot.base_quantity,
                        unit_cost: lot.unit_cost,
                        current_on_hand: lot.current_on_hand,
                        current_status: lot.current_status,
                        returned_base_quantity,
                        remaining_base_quantity,
                        available_base_quantity,
                    }
                })
                .collect();

            let tracking_matches_provenance = (item.tracks_lots || pre_lots.is_empty())
                && (item.tracks_serials || serials.is_empty());
            let site_on_hand_base = site_on_hand_by_product
                .get(&item.product_id)
                .copied()
                .unwrap_or(0.0)
                .max(0.0);
            let provenance_returnable_base = if !tracking_matches_provenance {
                0.0
            } else if item.tracks_serials {
                serials
                    .iter()
                    .filter(|s| {
                        s.current_site_id.as_deref() == Some(header.site_id.as_str())
                            && matches!(s.status.as_str(), "in_stock" | "returned")
                    })
                    .count() as f64
            } else if item.tracks_lots {
                pre_lots.iter().fold(0.0, |sum, l| {
                    round_quantity(sum + l.available_base_quantity, 12)
                })
            } else {
                site_on_hand_base
            };
            let physically_returnable_base = site_on_hand_base.min(provenance_returnable_base);
            let line_remaining_base =
                round_quantity(remaining_quantity * item.unit_equivalence, 12).max(0.0);
            let returnable_base = if item.tracks_stock
                && item.catalog_type != "variant_parent"
                && tracking_matches_provenance
                && item.unit_equivalence > 0.0
                && matches!(header.status.as_str(), "completed" | "partial_returned")
            {
                line_remaining_base.min(physically_returnable_base).max(0.0)
            } else {
                0.0
            };
            let returnable_quantity = if item.unit_equivalence > 0.0 {
                round_quantity(returnable_base / item.unit_equivalence, 12).max(0.0)
            } else {
                0.0
            };

            let mut remaining_lot_budget = if item.tracks_lots {
                returnable_base
            } else {
                0.0
            };
            for lot in &mut pre_lots {
                let avail = round_quantity(
                    lot.available_base_quantity
                        .min(remaining_lot_budget)
                        .max(0.0),
                    12,
                );
                remaining_lot_budget = round_quantity(remaining_lot_budget - avail, 12).max(0.0);
                lot.available_base_quantity = avail;
            }

            PurchaseItemDetailDto {
                id: item.id,
                purchase_id: item.purchase_id,
                product_id: item.product_id,
                source_order_item_id: item.source_order_item_id,
                product_name: item.product_name,
                product_sku: item.product_sku,
                tracks_lots: item.tracks_lots,
                tracks_serials: item.tracks_serials,
                quantity: item.quantity,
                unit_id: item.unit_id,
                unit_equivalence: item.unit_equivalence,
                unit_name: item.unit_name,
                unit_abbreviation: item.unit_abbreviation,
                cost_per_unit: item.cost_per_unit,
                base_unit_cost: item.base_unit_cost,
                total: item.total,
                serials,
                lots: pre_lots,
                returned_quantity,
                remaining_quantity,
                returnable_quantity,
            }
        })
        .collect();

    Ok(Some(PurchaseDetailRecord {
        id: header.id,
        tenant_id: header.tenant_id,
        purchase_number: header.purchase_number,
        provider_id: header.provider_id,
        provider_name: header.provider_name,
        order_id: header.order_id,
        source_order_number: header.source_order_number,
        site_id: header.site_id,
        site_name: header.site_name,
        status: header.status,
        subtotal: header.subtotal,
        total: header.total,
        notes: header.notes,
        document_type: header.document_type,
        document_number: header.document_number,
        created_by: header.created_by,
        sync_status: header.sync_status,
        sync_version: header.sync_version,
        created_at: header.created_at,
        updated_at: header.updated_at,
        document,
        returned_amount,
        returned_at,
        latest_return_reason,
        latest_return_created_by_name,
        return_count,
        returns,
        items,
    }))
}

// ============================================================================
// Orders Reads (`orders.{list,getById}`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ListOrdersInput {
    pub page: i64,
    pub per_page: i64,
    pub provider_id: Option<String>,
    pub status: Option<String>,
    pub from_date: Option<String>,
    pub to_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderListItem {
    pub id: String,
    pub tenant_id: String,
    pub order_number: String,
    pub provider_id: String,
    pub provider_name: String,
    pub site_id: String,
    pub site_name: String,
    pub status: String,
    pub subtotal: f64,
    pub total: f64,
    pub notes: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub linked_purchase_count: i64,
    pub received_purchase_id: Option<String>,
    pub received_purchase_number: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListOrdersResponse {
    pub items: Vec<OrderListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

fn append_orders_where(
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListOrdersInput,
    params_out: &mut Vec<SqlValue>,
) -> String {
    params_out.push(SqlValue::Text(tenant_id.to_string()));
    let mut clauses = vec![format!("o.tenant_id = ?{}", params_out.len())];
    if let Some(site_id) = paired_site_id {
        params_out.push(SqlValue::Text(site_id.to_string()));
        clauses.push(format!("o.site_id = ?{}", params_out.len()));
    }
    if let Some(ref prov_id) = input.provider_id {
        params_out.push(SqlValue::Text(prov_id.clone()));
        clauses.push(format!("o.provider_id = ?{}", params_out.len()));
    }
    if let Some(ref status) = input.status {
        params_out.push(SqlValue::Text(status.clone()));
        clauses.push(format!("o.status = ?{}", params_out.len()));
    }
    if let Some(ref from) = input.from_date {
        params_out.push(SqlValue::Text(from.clone()));
        clauses.push(format!("o.created_at >= ?{}", params_out.len()));
    }
    if let Some(ref to) = input.to_date {
        params_out.push(SqlValue::Text(to.clone()));
        clauses.push(format!("o.created_at <= ?{}", params_out.len()));
    }
    clauses.join(" AND ")
}

pub fn list_orders(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListOrdersInput,
) -> Result<ListOrdersResponse, DbError> {
    let offset = (input.page - 1) * input.per_page;

    let mut item_params = Vec::new();
    let where_items = append_orders_where(tenant_id, paired_site_id, input, &mut item_params);
    item_params.push(SqlValue::Integer(input.per_page));
    let lim_idx = item_params.len();
    item_params.push(SqlValue::Integer(offset));
    let off_idx = item_params.len();

    let mut stmt = conn.prepare(&format!(
        "SELECT
            o.id, o.tenant_id, o.order_number, o.provider_id, pr.name,
            o.site_id, s.name, o.status, o.subtotal, o.total, o.notes,
            o.created_by, o.sync_status, o.sync_version, o.created_at, o.updated_at
         FROM orders o
         INNER JOIN providers pr ON o.provider_id = pr.id
         INNER JOIN sites s ON o.site_id = s.id
         WHERE {where_items}
         ORDER BY o.created_at DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;

    let mut items: Vec<OrderListItem> = stmt
        .query_map(params_from_iter(item_params.iter()), |r| {
            Ok(OrderListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                order_number: r.get(2)?,
                provider_id: r.get(3)?,
                provider_name: r.get(4)?,
                site_id: r.get(5)?,
                site_name: r.get(6)?,
                status: r.get(7)?,
                subtotal: r.get(8)?,
                total: r.get(9)?,
                notes: r.get(10)?,
                created_by: r.get(11)?,
                sync_status: r.get(12)?,
                sync_version: r.get(13)?,
                created_at: r.get(14)?,
                updated_at: r.get(15)?,
                linked_purchase_count: 0,
                received_purchase_id: None,
                received_purchase_number: None,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut count_params = Vec::new();
    let where_count = append_orders_where(tenant_id, paired_site_id, input, &mut count_params);
    let total_items: i64 = conn.query_row(
        &format!("SELECT count(*) FROM orders o WHERE {where_count}"),
        params_from_iter(count_params.iter()),
        |r| r.get(0),
    )?;

    if !items.is_empty() {
        let mut lp_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        let in_clause = placeholders_from(2, items.len());
        for item in &items {
            lp_params.push(SqlValue::Text(item.id.clone()));
        }
        let mut lp_stmt = conn.prepare(&format!(
            "SELECT order_id, id, purchase_number
             FROM purchases
             WHERE tenant_id = ?1 AND order_id IN ({in_clause})
             ORDER BY created_at DESC"
        ))?;
        let mut counts: HashMap<String, i64> = HashMap::new();
        let mut latest: HashMap<String, (String, String)> = HashMap::new();
        for row in lp_stmt.query_map(params_from_iter(lp_params.iter()), |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (oid_opt, pid, pnum) = row?;
            if let Some(oid) = oid_opt {
                *counts.entry(oid.clone()).or_insert(0) += 1;
                latest.entry(oid).or_insert((pid, pnum));
            }
        }
        for item in &mut items {
            item.linked_purchase_count = counts.get(&item.id).copied().unwrap_or(0);
            if let Some((pid, pnum)) = latest.get(&item.id) {
                item.received_purchase_id = Some(pid.clone());
                item.received_purchase_number = Some(pnum.clone());
            }
        }
    }

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListOrdersResponse {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedOrderPurchaseDto {
    pub id: String,
    pub purchase_number: String,
    pub status: String,
    pub total: f64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderItemDetailDto {
    pub id: String,
    pub order_id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub tracks_serials: bool,
    pub quantity: f64,
    pub unit_id: String,
    pub unit_equivalence: f64,
    pub unit_name: String,
    pub unit_abbreviation: String,
    pub cost_per_unit: f64,
    pub base_unit_cost: f64,
    pub total: f64,
    pub received_quantity: f64,
    pub remaining_quantity: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderDetailRecord {
    pub id: String,
    pub tenant_id: String,
    pub order_number: String,
    pub provider_id: String,
    pub provider_name: String,
    pub site_id: String,
    pub site_name: String,
    pub status: String,
    pub subtotal: f64,
    pub total: f64,
    pub notes: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub linked_purchase_count: i64,
    pub linked_purchases: Vec<LinkedOrderPurchaseDto>,
    pub received_purchase_id: Option<String>,
    pub received_purchase_number: Option<String>,
    pub items: Vec<OrderItemDetailDto>,
}

pub fn get_order_record(
    conn: &Connection,
    tenant_id: &str,
    order_id: &str,
) -> Result<Option<OrderDetailRecord>, DbError> {
    struct Header {
        id: String,
        tenant_id: String,
        order_number: String,
        provider_id: String,
        provider_name: String,
        site_id: String,
        site_name: String,
        status: String,
        subtotal: f64,
        total: f64,
        notes: Option<String>,
        created_by: String,
        sync_status: Option<String>,
        sync_version: Option<i64>,
        created_at: String,
        updated_at: String,
    }
    let header = conn
        .query_row(
            "SELECT
                o.id, o.tenant_id, o.order_number, o.provider_id, pr.name,
                o.site_id, s.name, o.status, o.subtotal, o.total, o.notes,
                o.created_by, o.sync_status, o.sync_version, o.created_at, o.updated_at
             FROM orders o
             INNER JOIN providers pr ON o.provider_id = pr.id
             INNER JOIN sites s ON o.site_id = s.id
             WHERE o.id = ?1 AND o.tenant_id = ?2
             LIMIT 1",
            params![order_id, tenant_id],
            |r| {
                Ok(Header {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    order_number: r.get(2)?,
                    provider_id: r.get(3)?,
                    provider_name: r.get(4)?,
                    site_id: r.get(5)?,
                    site_name: r.get(6)?,
                    status: r.get(7)?,
                    subtotal: r.get(8)?,
                    total: r.get(9)?,
                    notes: r.get(10)?,
                    created_by: r.get(11)?,
                    sync_status: r.get(12)?,
                    sync_version: r.get(13)?,
                    created_at: r.get(14)?,
                    updated_at: r.get(15)?,
                })
            },
        )
        .optional()?;

    let Some(header) = header else {
        return Ok(None);
    };

    let mut lp_stmt = conn.prepare(
        "SELECT id, purchase_number, status, total, created_at
         FROM purchases
         WHERE tenant_id = ?1 AND order_id = ?2
         ORDER BY created_at DESC",
    )?;
    let linked_purchases: Vec<LinkedOrderPurchaseDto> = lp_stmt
        .query_map(params![tenant_id, order_id], |r| {
            Ok(LinkedOrderPurchaseDto {
                id: r.get(0)?,
                purchase_number: r.get(1)?,
                status: r.get(2)?,
                total: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut rq_stmt = conn.prepare(
        "SELECT pi.source_order_item_id, coalesce(sum(pi.quantity), 0)
         FROM purchase_items pi
         INNER JOIN purchases p ON pi.purchase_id = p.id
         WHERE p.tenant_id = ?1
           AND p.order_id = ?2
           AND p.status IN ('completed', 'partial_returned', 'returned')
         GROUP BY pi.source_order_item_id",
    )?;
    let mut received_map: HashMap<String, f64> = HashMap::new();
    for row in rq_stmt.query_map(params![tenant_id, order_id], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (soid_opt, qty) = row?;
        if let Some(soid) = soid_opt {
            received_map.insert(soid, qty);
        }
    }

    let mut item_stmt = conn.prepare(
        "SELECT
            oi.id, oi.order_id, oi.product_id, p.name, p.sku, p.tracks_serials,
            oi.quantity, oi.unit_id, oi.unit_equivalence, u.name, u.abbreviation,
            oi.cost_per_unit, oi.base_unit_cost, oi.total
         FROM order_items oi
         INNER JOIN products p ON oi.product_id = p.id
         INNER JOIN units u ON oi.unit_id = u.id
         WHERE oi.order_id = ?1",
    )?;
    let items: Vec<OrderItemDetailDto> = item_stmt
        .query_map(params![order_id], |r| {
            let id: String = r.get(0)?;
            let quantity: f64 = r.get(6)?;
            let received_quantity = received_map.get(&id).copied().unwrap_or(0.0);
            Ok(OrderItemDetailDto {
                id,
                order_id: r.get(1)?,
                product_id: r.get(2)?,
                product_name: r.get(3)?,
                product_sku: r.get(4)?,
                tracks_serials: r.get::<_, i64>(5)? != 0,
                quantity,
                unit_id: r.get(7)?,
                unit_equivalence: r.get(8)?,
                unit_name: r.get(9)?,
                unit_abbreviation: r.get(10)?,
                cost_per_unit: r.get(11)?,
                base_unit_cost: r.get(12)?,
                total: r.get(13)?,
                received_quantity,
                remaining_quantity: quantity - received_quantity,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let latest = linked_purchases.first();
    let received_purchase_id = latest.map(|p| p.id.clone());
    let received_purchase_number = latest.map(|p| p.purchase_number.clone());
    let linked_purchase_count = linked_purchases.len() as i64;

    Ok(Some(OrderDetailRecord {
        id: header.id,
        tenant_id: header.tenant_id,
        order_number: header.order_number,
        provider_id: header.provider_id,
        provider_name: header.provider_name,
        site_id: header.site_id,
        site_name: header.site_name,
        status: header.status,
        subtotal: header.subtotal,
        total: header.total,
        notes: header.notes,
        created_by: header.created_by,
        sync_status: header.sync_status,
        sync_version: header.sync_version,
        created_at: header.created_at,
        updated_at: header.updated_at,
        linked_purchase_count,
        linked_purchases,
        received_purchase_id,
        received_purchase_number,
        items,
    }))
}
