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
