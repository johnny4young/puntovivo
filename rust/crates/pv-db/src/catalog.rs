//! Catalog read repositories (`categories.list`, `categories.getById`,
//! `products.categoryCounts`, `products.topSelling`).

use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params,
    types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_epoch_ms, now_iso_utc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub description: Option<String>,
    pub parent_id: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaginatedCategories {
    pub items: Vec<CategoryRow>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone)]
pub struct ListCategoriesInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub parent_id: Option<Option<String>>,
}

pub fn list_categories(
    conn: &Connection,
    tenant_id: &str,
    input: &ListCategoriesInput,
) -> Result<PaginatedCategories, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        conds.push("name LIKE ?".to_string());
        vals.push(SqlValue::Text(format!("%{s}%")));
    }
    if let Some(ref parent_opt) = input.parent_id {
        match parent_opt {
            None => conds.push("parent_id IS NULL".to_string()),
            Some(pid) if pid.is_empty() => conds.push("parent_id IS NULL".to_string()),
            Some(pid) => {
                conds.push("parent_id = ?".to_string());
                vals.push(SqlValue::Text(pid.clone()));
            }
        }
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM categories WHERE {where_sql}");
    let total_items: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (input.page - 1) * input.per_page;
    let items_sql = format!(
        "SELECT id, tenant_id, name, description, parent_id, version, created_at, updated_at
         FROM categories
         WHERE {where_sql}
         LIMIT ? OFFSET ?"
    );
    let mut item_vals = vals;
    item_vals.push(SqlValue::Integer(input.per_page));
    item_vals.push(SqlValue::Integer(offset));

    let mut stmt = conn.prepare(&items_sql)?;
    let items: Vec<CategoryRow> = stmt
        .query_map(rusqlite::params_from_iter(item_vals), |r| {
            Ok(CategoryRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                name: r.get(2)?,
                description: r.get(3)?,
                parent_id: r.get(4)?,
                version: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(PaginatedCategories {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

pub fn get_category_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<CategoryRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, name, description, parent_id, version, created_at, updated_at
             FROM categories
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, tenant_id],
            |r| {
                Ok(CategoryRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    name: r.get(2)?,
                    description: r.get(3)?,
                    parent_id: r.get(4)?,
                    version: r.get(5)?,
                    created_at: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()?)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryCountItem {
    pub category_id: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductCategoryCounts {
    pub total: i64,
    pub categories: Vec<CategoryCountItem>,
}

pub fn product_category_counts(
    conn: &Connection,
    tenant_id: &str,
) -> Result<ProductCategoryCounts, DbError> {
    let mut stmt = conn.prepare(
        "SELECT category_id, COUNT(*)
         FROM products
         WHERE tenant_id = ?1
           AND is_active = 1
           AND catalog_type <> 'variant_parent'
         GROUP BY category_id",
    )?;
    let mut total = 0i64;
    let mut categories = Vec::new();
    let rows = stmt.query_map(params![tenant_id], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (cat_id, count) = row?;
        total += count;
        if let Some(cid) = cat_id
            && !cid.is_empty()
        {
            categories.push(CategoryCountItem {
                category_id: cid,
                count,
            });
        }
    }
    Ok(ProductCategoryCounts { total, categories })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopSellingProductRow {
    pub product_id: String,
    pub name: String,
    pub sku: String,
    pub price: f64,
    pub category_id: Option<String>,
    pub quantity: f64,
}

pub fn top_selling_products(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    days: i64,
    limit: i64,
) -> Result<Vec<TopSellingProductRow>, DbError> {
    let since_ms = now_epoch_ms() - days * 86_400_000;
    let since_iso = epoch_ms_to_iso_utc(since_ms);

    let mut stmt = conn.prepare(
        "SELECT p.id, p.name, p.sku, p.price, p.category_id,
                SUM(si.quantity * COALESCE(si.unit_equivalence, 1)) AS qty
         FROM sale_items si
         INNER JOIN sales s ON si.sale_id = s.id
         INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id
         INNER JOIN products p ON si.product_id = p.id AND p.tenant_id = ?1
         WHERE s.tenant_id = ?1
           AND cs.tenant_id = ?1
           AND cs.site_id = ?2
           AND s.status = 'completed'
           AND (s.return_state IS NULL OR s.return_state <> 'refunded')
           AND s.created_at >= ?3
           AND p.is_active = 1
         GROUP BY p.id
         HAVING qty >= 1
         ORDER BY qty DESC
         LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id, since_iso, limit], |r| {
            Ok(TopSellingProductRow {
                product_id: r.get(0)?,
                name: r.get(1)?,
                sku: r.get(2)?,
                price: r.get(3)?,
                category_id: r.get(4)?,
                quantity: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Debug)]
pub enum CategoryWriteError {
    NotFound,
    ParentNotFound,
    SelfParent,
    HierarchyCycle,
    StaleVersion { expected: i64 },
    HasChildren,
    HasProviderAssignments,
    Db(DbError),
}

impl From<DbError> for CategoryWriteError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for CategoryWriteError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

fn category_audit_snapshot(row: &CategoryRow) -> Value {
    json!({
        "name": row.name,
        "description": row.description,
        "parentId": row.parent_id,
    })
}

fn assert_valid_parent_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    category_id: Option<&str>,
    parent_id: Option<&str>,
) -> Result<(), CategoryWriteError> {
    let Some(pid) = parent_id.filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if category_id == Some(pid) {
        return Err(CategoryWriteError::SelfParent);
    }
    let Some(parent) = get_category_by_id(tx, tenant_id, pid)? else {
        return Err(CategoryWriteError::ParentNotFound);
    };
    let Some(cid) = category_id else {
        return Ok(());
    };
    let mut cur = parent.parent_id;
    while let Some(ref next_pid) = cur {
        if next_pid == cid {
            return Err(CategoryWriteError::HierarchyCycle);
        }
        cur = get_category_by_id(tx, tenant_id, next_pid)?.and_then(|c| c.parent_id);
    }
    Ok(())
}

pub fn list_categories_tree(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<CategoryRow>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, name, description, parent_id, version, created_at, updated_at
         FROM categories
         WHERE tenant_id = ?1
         ORDER BY name ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id], |r| {
            Ok(CategoryRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                name: r.get(2)?,
                description: r.get(3)?,
                parent_id: r.get(4)?,
                version: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[allow(clippy::too_many_arguments)]
pub fn create_category_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    name: &str,
    description: Option<&str>,
    parent_id: Option<&str>,
) -> Result<CategoryRow, CategoryWriteError> {
    let id = nanoid_21();
    let now = now_iso_utc();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_valid_parent_in_tx(&tx, tenant_id, None, parent_id)?;

    tx.execute(
        "INSERT INTO categories (id, tenant_id, name, description, parent_id, version, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6)",
        params![id, tenant_id, name, description, parent_id, now],
    )?;

    let sync_payload = json!({
        "id": id,
        "name": name,
        "description": description,
        "parentId": parent_id,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "categories",
            entity_id: &id,
            operation: "create",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let created = get_category_by_id(&tx, tenant_id, &id)?.ok_or(CategoryWriteError::NotFound)?;
    let after = category_audit_snapshot(&created);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "category.create",
            resource_type: "category",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: Some(&now),
        },
    )?;

    tx.commit()?;
    Ok(created)
}

#[allow(clippy::too_many_arguments)]
pub fn update_category_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    id: &str,
    version: i64,
    name: Option<&str>,
    description: Option<&str>,
    parent_id: Option<Option<&str>>,
) -> Result<CategoryRow, CategoryWriteError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get_category_by_id(&tx, tenant_id, id)? else {
        return Err(CategoryWriteError::NotFound);
    };

    if let Some(next_parent) = parent_id {
        assert_valid_parent_in_tx(&tx, tenant_id, Some(id), next_parent)?;
    }

    let next_name = name.unwrap_or(&before.name);
    let next_desc = match description {
        Some(d) => Some(d),
        None => before.description.as_deref(),
    };
    let next_parent = match parent_id {
        Some(p) => p,
        None => before.parent_id.as_deref(),
    };
    let next_version = version + 1;

    let changed = tx.execute(
        "UPDATE categories
         SET name = ?1, description = ?2, parent_id = ?3, version = ?4, updated_at = ?5
         WHERE id = ?6 AND tenant_id = ?7 AND version = ?8",
        params![
            next_name,
            next_desc,
            next_parent,
            next_version,
            now,
            id,
            tenant_id,
            version
        ],
    )?;
    if changed != 1 {
        return Err(CategoryWriteError::StaleVersion { expected: version });
    }

    let sync_payload = json!({
        "id": id,
        "name": next_name,
        "description": next_desc,
        "parentId": next_parent,
        "version": next_version,
        "updatedAt": now,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "categories",
            entity_id: id,
            operation: "update",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let updated = get_category_by_id(&tx, tenant_id, id)?.ok_or(CategoryWriteError::NotFound)?;
    let before_snap = category_audit_snapshot(&before);
    let after_snap = category_audit_snapshot(&updated);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "category.update",
            resource_type: "category",
            resource_id: id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: Some(&now),
        },
    )?;

    tx.commit()?;
    Ok(updated)
}

pub fn delete_category_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    id: &str,
) -> Result<(), CategoryWriteError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(existing) = get_category_by_id(&tx, tenant_id, id)? else {
        return Err(CategoryWriteError::NotFound);
    };

    let has_child: Option<String> = tx
        .query_row(
            "SELECT id FROM categories WHERE parent_id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if has_child.is_some() {
        return Err(CategoryWriteError::HasChildren);
    }

    let has_provider: Option<String> = tx
        .query_row(
            "SELECT id FROM category_x_provider WHERE tenant_id = ?1 AND category_id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    if has_provider.is_some() {
        return Err(CategoryWriteError::HasProviderAssignments);
    }

    tx.execute(
        "DELETE FROM categories WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;

    let sync_payload = json!({ "id": id });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "categories",
            entity_id: id,
            operation: "delete",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let before_snap = category_audit_snapshot(&existing);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "category.delete",
            resource_type: "category",
            resource_id: id,
            before: Some(&before_snap),
            after: None,
            metadata: None,
            operation_id: None,
            id: None,
            created_at: Some(&now),
        },
    )?;

    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteQuickKeyRow {
    pub id: String,
    pub position: i64,
    pub kind: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub category_id: Option<String>,
    pub sellable: bool,
    pub unit_id: Option<String>,
    pub unit_abbreviation: Option<String>,
    pub label: Option<String>,
    pub colour: Option<String>,
    pub catalog_price: f64,
}

pub fn list_site_quick_keys(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<SiteQuickKeyRow>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT qk.id, qk.position, qk.kind, qk.product_id,
                p.name, p.sku, p.category_id, p.is_active, p.catalog_type, p.price,
                uxp.unit_id, u.abbreviation, uxp.price,
                qk.label, qk.colour
         FROM site_quick_keys qk
         INNER JOIN products p
           ON p.id = qk.product_id AND p.tenant_id = ?1
         LEFT JOIN unit_x_product uxp
           ON uxp.product_id = qk.product_id AND uxp.unit_id = qk.unit_id
         LEFT JOIN units u
           ON u.id = uxp.unit_id AND u.tenant_id = ?1
         WHERE qk.tenant_id = ?1 AND qk.site_id = ?2
         ORDER BY qk.position ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id], |r| {
            let is_active: Option<i64> = r.get(7)?;
            let catalog_type: String = r.get(8)?;
            let product_price: f64 = r.get(9)?;
            let unit_price: Option<f64> = r.get(12)?;
            Ok(SiteQuickKeyRow {
                id: r.get(0)?,
                position: r.get(1)?,
                kind: r.get(2)?,
                product_id: r.get(3)?,
                product_name: r.get(4)?,
                product_sku: r.get(5)?,
                category_id: r.get(6)?,
                sellable: is_active != Some(0) && catalog_type != "variant_parent",
                unit_id: r.get(10)?,
                unit_abbreviation: r.get(11)?,
                label: r.get(13)?,
                colour: r.get(14)?,
                catalog_price: unit_price.unwrap_or(product_price),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashCloseSettingsView {
    pub blind_close: bool,
    pub cash_rounding_step: Option<i64>,
    pub allow_managers_profit_in_day_close: bool,
    pub payment_fee_rates: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashCloseSettingsResponse {
    pub blind_close: bool,
    pub cash_rounding_step: Option<i64>,
    pub allow_managers_profit_in_day_close: bool,
    pub payment_fee_rates: serde_json::Map<String, Value>,
    pub defaults: CashCloseSettingsView,
}

const FEE_METHODS: &[&str] = &[
    "cash",
    "card",
    "transfer",
    "credit",
    "loyalty",
    "store_credit",
    "other",
];

pub fn get_cash_close_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<CashCloseSettingsResponse, DbError> {
    let settings_raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let root: Value = settings_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));
    let cc = root.get("cashClose").and_then(Value::as_object);

    let blind_close = cc
        .and_then(|o| o.get("blindClose"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let cash_rounding_step = cc
        .and_then(|o| o.get("cashRoundingStep"))
        .and_then(Value::as_i64)
        .filter(|&s| crate::money::is_valid_cash_rounding_step(s));
    let allow_managers_profit_in_day_close = cc
        .and_then(|o| o.get("allowManagersProfitInDayClose"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut fee_rates = serde_json::Map::new();
    if let Some(raw_rates) = cc
        .and_then(|o| o.get("paymentFeeRates"))
        .and_then(Value::as_object)
    {
        for &method in FEE_METHODS {
            if let Some(val) = raw_rates.get(method).and_then(Value::as_f64)
                && val.is_finite()
            {
                let rounded = crate::money::round_money(val);
                if rounded > 0.0 && rounded <= 100.0 {
                    fee_rates.insert(method.to_string(), json!(rounded));
                }
            }
        }
    }

    Ok(CashCloseSettingsResponse {
        blind_close,
        cash_rounding_step,
        allow_managers_profit_in_day_close,
        payment_fee_rates: fee_rates,
        defaults: CashCloseSettingsView {
            blind_close: true,
            cash_rounding_step: None,
            allow_managers_profit_in_day_close: false,
            payment_fee_rates: serde_json::Map::new(),
        },
    })
}

// ============================================================================
// Site Quick Keys mutations
// ============================================================================

pub const MAX_SITE_QUICK_KEYS: usize = 8;

pub const SITE_QUICK_KEY_COLOURS: &[&str] = &[
    "orange", "yellow", "slate", "green", "lime", "sky", "violet", "red",
];

#[derive(Debug)]
pub enum QuickKeyError {
    NotFound {
        error_code: Option<&'static str>,
        message: &'static str,
    },
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: &'static str,
    },
    Db(DbError),
}

impl From<DbError> for QuickKeyError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for QuickKeyError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone)]
pub struct SetQuickKeyInput {
    pub id: Option<String>,
    pub kind: String,
    pub product_id: String,
    pub unit_id: Option<String>,
    pub label: Option<Option<String>>,
    pub colour: Option<Option<String>>,
}

struct StoredQuickKey {
    id: String,
    position: i64,
    kind: String,
    product_id: String,
    unit_id: Option<String>,
    label: Option<String>,
    colour: Option<String>,
}

fn ensure_site_exists_any_status(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), QuickKeyError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if found.is_none() {
        return Err(QuickKeyError::NotFound {
            error_code: None,
            message: "Site not found",
        });
    }
    Ok(())
}

fn load_stored_site_keys(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<StoredQuickKey>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, position, kind, product_id, unit_id, label, colour
         FROM site_quick_keys
         WHERE tenant_id = ?1 AND site_id = ?2
         ORDER BY position ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id], |r| {
            Ok(StoredQuickKey {
                id: r.get(0)?,
                position: r.get(1)?,
                kind: r.get(2)?,
                product_id: r.get(3)?,
                unit_id: r.get(4)?,
                label: r.get(5)?,
                colour: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn assert_sellable_product(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    unit_id: Option<&str>,
) -> Result<(), QuickKeyError> {
    let prod: Option<(Option<i64>, String)> = conn
        .query_row(
            "SELECT is_active, catalog_type FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![product_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match prod {
        None => {
            return Err(QuickKeyError::NotFound {
                error_code: Some("QUICK_KEY_PRODUCT_INVALID"),
                message: "This product cannot be a quick key",
            });
        }
        Some((is_active, catalog_type))
            if is_active == Some(0) || catalog_type == "variant_parent" =>
        {
            return Err(QuickKeyError::BadRequest {
                error_code: "QUICK_KEY_PRODUCT_INVALID",
                message: "This product cannot be a quick key".to_string(),
                details: None,
            });
        }
        Some(_) => {}
    }

    if let Some(uid) = unit_id {
        let assigned: Option<String> = conn
            .query_row(
                "SELECT id FROM unit_x_product WHERE product_id = ?1 AND unit_id = ?2 LIMIT 1",
                params![product_id, uid],
                |r| r.get(0),
            )
            .optional()?;
        if assigned.is_none() {
            return Err(QuickKeyError::BadRequest {
                error_code: "QUICK_KEY_UNIT_INVALID",
                message: "The product is not sold in this unit".to_string(),
                details: None,
            });
        }
    }
    Ok(())
}

pub fn set_site_quick_key_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    input: &SetQuickKeyInput,
) -> Result<Vec<SiteQuickKeyRow>, QuickKeyError> {
    ensure_site_exists_any_status(tx, tenant_id, site_id)?;
    assert_sellable_product(tx, tenant_id, &input.product_id, input.unit_id.as_deref())?;

    let keys = load_stored_site_keys(tx, tenant_id, site_id)?;
    let duplicate = keys.iter().any(|k| {
        input.id.as_deref() != Some(k.id.as_str())
            && k.kind == input.kind
            && k.product_id == input.product_id
            && k.unit_id.as_deref() == input.unit_id.as_deref()
    });
    if duplicate {
        return Err(QuickKeyError::Conflict {
            error_code: "QUICK_KEY_DUPLICATE",
            message: "This key already exists",
        });
    }

    let cleaned_label = input.label.as_ref().map(|opt| {
        opt.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    });
    let now = now_iso_utc();

    if let Some(ref edit_id) = input.id {
        let Some(existing) = keys.iter().find(|k| &k.id == edit_id) else {
            return Err(QuickKeyError::NotFound {
                error_code: Some("QUICK_KEY_NOT_FOUND"),
                message: "Quick key not found",
            });
        };
        let next_label = match cleaned_label {
            None => existing.label.clone(),
            Some(v) => v,
        };
        let next_colour = match &input.colour {
            None => existing.colour.clone(),
            Some(v) => v.clone(),
        };
        tx.execute(
            "UPDATE site_quick_keys
             SET kind = ?1, product_id = ?2, unit_id = ?3, label = ?4, colour = ?5,
                 updated_at = ?6, updated_by = ?7
             WHERE id = ?8 AND tenant_id = ?9",
            params![
                input.kind,
                input.product_id,
                input.unit_id,
                next_label,
                next_colour,
                now,
                user_id,
                existing.id,
                tenant_id,
            ],
        )?;
    } else {
        if keys.len() >= MAX_SITE_QUICK_KEYS {
            return Err(QuickKeyError::BadRequest {
                error_code: "QUICK_KEY_LIMIT_REACHED",
                message: format!("A site can have at most {MAX_SITE_QUICK_KEYS} quick keys"),
                details: Some(json!({ "max": MAX_SITE_QUICK_KEYS })),
            });
        }
        let next_pos = keys.last().map_or(0, |k| k.position + 1);
        let next_colour = match &input.colour {
            Some(v) => v.clone(),
            None => {
                let picked = SITE_QUICK_KEY_COLOURS
                    .iter()
                    .copied()
                    .find(|c| !keys.iter().any(|k| k.colour.as_deref() == Some(*c)))
                    .unwrap_or(SITE_QUICK_KEY_COLOURS[0]);
                Some(picked.to_string())
            }
        };
        let id = nanoid_21();
        tx.execute(
            "INSERT INTO site_quick_keys (
                id, tenant_id, site_id, position, kind, product_id, unit_id,
                label, colour, created_by, updated_by, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11, ?11)",
            params![
                id,
                tenant_id,
                site_id,
                next_pos,
                input.kind,
                input.product_id,
                input.unit_id,
                cleaned_label.flatten(),
                next_colour,
                user_id,
                now,
            ],
        )?;
    }

    Ok(list_site_quick_keys(tx, tenant_id, site_id)?)
}

pub fn reorder_site_quick_keys_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    ids: &[String],
) -> Result<Vec<SiteQuickKeyRow>, QuickKeyError> {
    ensure_site_exists_any_status(tx, tenant_id, site_id)?;
    let keys = load_stored_site_keys(tx, tenant_id, site_id)?;
    let id_set: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    let same_set = ids.len() == keys.len()
        && id_set.len() == ids.len()
        && keys.iter().all(|k| id_set.contains(k.id.as_str()));
    if !same_set {
        return Err(QuickKeyError::BadRequest {
            error_code: "QUICK_KEY_ORDER_INVALID",
            message: "The new order must list every key of the site once".to_string(),
            details: None,
        });
    }

    let current_pos: std::collections::HashMap<&str, i64> =
        keys.iter().map(|k| (k.id.as_str(), k.position)).collect();
    let now = now_iso_utc();
    for (idx, id) in ids.iter().enumerate() {
        let pos = idx as i64;
        if current_pos.get(id.as_str()) == Some(&pos) {
            continue;
        }
        tx.execute(
            "UPDATE site_quick_keys
             SET position = ?1, updated_at = ?2, updated_by = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND site_id = ?6",
            params![pos, now, user_id, id, tenant_id, site_id],
        )?;
    }
    Ok(list_site_quick_keys(tx, tenant_id, site_id)?)
}

pub fn remove_site_quick_key_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    id: &str,
) -> Result<Vec<SiteQuickKeyRow>, QuickKeyError> {
    ensure_site_exists_any_status(tx, tenant_id, site_id)?;
    let deleted_pos: Option<i64> = tx
        .query_row(
            "SELECT position FROM site_quick_keys
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 LIMIT 1",
            params![id, tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(deleted_pos) = deleted_pos else {
        return Err(QuickKeyError::NotFound {
            error_code: Some("QUICK_KEY_NOT_FOUND"),
            message: "Quick key not found",
        });
    };
    tx.execute(
        "DELETE FROM site_quick_keys WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3",
        params![id, tenant_id, site_id],
    )?;
    let now = now_iso_utc();
    tx.execute(
        "UPDATE site_quick_keys
         SET position = position - 1, updated_at = ?1, updated_by = ?2
         WHERE tenant_id = ?3 AND site_id = ?4 AND position > ?5",
        params![now, user_id, tenant_id, site_id, deleted_pos],
    )?;
    Ok(list_site_quick_keys(tx, tenant_id, site_id)?)
}

pub fn import_local_quick_keys_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    product_ids: &[String],
) -> Result<Vec<SiteQuickKeyRow>, QuickKeyError> {
    ensure_site_exists_any_status(tx, tenant_id, site_id)?;
    if !load_stored_site_keys(tx, tenant_id, site_id)?.is_empty() {
        return Ok(list_site_quick_keys(tx, tenant_id, site_id)?);
    }

    let mut seen = std::collections::HashSet::new();
    let mut requested = Vec::new();
    for pid in product_ids {
        if seen.insert(pid.clone()) {
            requested.push(pid.clone());
        }
    }
    if requested.is_empty() {
        return Ok(list_site_quick_keys(tx, tenant_id, site_id)?);
    }

    let ids_json = serde_json::to_string(&requested).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = tx.prepare(
        "SELECT id, is_active, catalog_type FROM products
         WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
    )?;
    let sellable: std::collections::HashSet<String> = stmt
        .query_map(params![tenant_id, ids_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .filter_map(|row| row.ok())
        .filter(|(_, is_active, ct)| *is_active != Some(0) && ct != "variant_parent")
        .map(|(id, _, _)| id)
        .collect();
    drop(stmt);

    let accepted: Vec<&String> = requested
        .iter()
        .filter(|id| sellable.contains(*id))
        .take(MAX_SITE_QUICK_KEYS)
        .collect();
    let now = now_iso_utc();
    for (pos, product_id) in accepted.into_iter().enumerate() {
        let id = nanoid_21();
        let colour = SITE_QUICK_KEY_COLOURS[pos % SITE_QUICK_KEY_COLOURS.len()];
        tx.execute(
            "INSERT INTO site_quick_keys (
                id, tenant_id, site_id, position, kind, product_id, unit_id,
                label, colour, created_by, updated_by, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, 'product', ?5, NULL, NULL, ?6, ?7, ?7, ?8, ?8)",
            params![
                id, tenant_id, site_id, pos as i64, product_id, colour, user_id, now
            ],
        )?;
    }

    Ok(list_site_quick_keys(tx, tenant_id, site_id)?)
}

// ============================================================================
// Cash Close Settings mutation
// ============================================================================

#[derive(Debug, Clone, Default)]
pub struct UpdateCashCloseSettingsPatch {
    pub blind_close: Option<bool>,
    pub cash_rounding_step: Option<Option<i64>>,
    pub allow_managers_profit_in_day_close: Option<bool>,
    pub payment_fee_rates: Option<serde_json::Map<String, Value>>,
}

fn normalize_payment_fee_rates(
    raw: &serde_json::Map<String, Value>,
) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    for &method in FEE_METHODS {
        if let Some(val) = raw.get(method).and_then(Value::as_f64)
            && val.is_finite()
        {
            let rounded = crate::money::round_money(val);
            if rounded > 0.0 && rounded <= 100.0 {
                out.insert(method.to_string(), json!(rounded));
            }
        }
    }
    out
}

fn fee_rates_equal(a: &serde_json::Map<String, Value>, b: &serde_json::Map<String, Value>) -> bool {
    FEE_METHODS.iter().all(|&m| {
        let av = a.get(m).and_then(Value::as_f64).unwrap_or(0.0);
        let bv = b.get(m).and_then(Value::as_f64).unwrap_or(0.0);
        (av - bv).abs() < f64::EPSILON
    })
}

pub fn update_cash_close_settings_tx(
    tx: &rusqlite::Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    patch: &UpdateCashCloseSettingsPatch,
) -> Result<CashCloseSettingsView, DbError> {
    let raw_settings: Option<String> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let mut root: Value = raw_settings
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));
    if !root.is_object() {
        root = json!({});
    }
    let cc = root.get("cashClose").and_then(Value::as_object);
    let before = CashCloseSettingsView {
        blind_close: cc
            .and_then(|o| o.get("blindClose"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        cash_rounding_step: cc
            .and_then(|o| o.get("cashRoundingStep"))
            .and_then(Value::as_i64)
            .filter(|&s| crate::money::is_valid_cash_rounding_step(s)),
        allow_managers_profit_in_day_close: cc
            .and_then(|o| o.get("allowManagersProfitInDayClose"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        payment_fee_rates: cc
            .and_then(|o| o.get("paymentFeeRates"))
            .and_then(Value::as_object)
            .map(normalize_payment_fee_rates)
            .unwrap_or_default(),
    };

    if patch.blind_close.is_none()
        && patch.cash_rounding_step.is_none()
        && patch.allow_managers_profit_in_day_close.is_none()
        && patch.payment_fee_rates.is_none()
    {
        return Ok(before);
    }

    let next_rates = match &patch.payment_fee_rates {
        None => before.payment_fee_rates.clone(),
        Some(patch_map) => {
            let mut merged = before.payment_fee_rates.clone();
            for (k, v) in patch_map {
                merged.insert(k.clone(), v.clone());
            }
            normalize_payment_fee_rates(&merged)
        }
    };

    let after = CashCloseSettingsView {
        blind_close: patch.blind_close.unwrap_or(before.blind_close),
        cash_rounding_step: match patch.cash_rounding_step {
            None => before.cash_rounding_step,
            Some(opt) => opt.filter(|&s| crate::money::is_valid_cash_rounding_step(s)),
        },
        allow_managers_profit_in_day_close: patch
            .allow_managers_profit_in_day_close
            .unwrap_or(before.allow_managers_profit_in_day_close),
        payment_fee_rates: next_rates,
    };

    let changed = before.blind_close != after.blind_close
        || before.cash_rounding_step != after.cash_rounding_step
        || before.allow_managers_profit_in_day_close != after.allow_managers_profit_in_day_close
        || !fee_rates_equal(&before.payment_fee_rates, &after.payment_fee_rates);
    if !changed {
        return Ok(before);
    }

    let after_val = serde_json::to_value(&after).unwrap_or_else(|_| json!({}));
    if let Some(obj) = root.as_object_mut() {
        obj.insert("cashClose".to_string(), after_val.clone());
    }
    let now = now_iso_utc();
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![root.to_string(), now, tenant_id],
    )?;

    let before_val = serde_json::to_value(&before).unwrap_or_else(|_| json!({}));
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "cash_close.settings.update",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(after)
}
