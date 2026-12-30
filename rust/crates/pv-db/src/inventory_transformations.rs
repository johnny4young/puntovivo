//! Saved inventory transformation recipes and immutable executions / reversals.
//!
//! Mirrors `packages/server/src/trpc/routers/inventoryTransformations.ts`,
//! `services/inventory-transformations/queries.ts`, and
//! `application/inventory/{transformationRecipes,executeInventoryTransformation,voidInventoryTransformation}.ts`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::complete_command_in_tx;
use crate::inventory_lots::{
    ExactLotAllocation, InventoryLotsError, LotCommandMeta, ReceiveInventoryLotParams,
    consume_exact_inventory_lots_in_tx, enqueue_inventory_lot_snapshots_in_tx, is_lot_expired_at,
    receive_inventory_lot_in_tx, restore_exact_inventory_lot_in_tx, try_round_money_to_safe_cents,
};
use crate::inventory_write::{
    InventoryWriteError, ValueDeltaCents, apply_inventory_balance_delta_full_in_tx,
    apply_product_value_delta, from_cents_f64, get_product_stock_total_in_tx,
    get_site_on_hand_in_tx, plan_product_value_delta, read_product_valuation, round_quantity,
    to_cents_i128,
};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, calendar_day_in_timezone,
    resolve_tenant_business_clock,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const QUANTITY_EPSILON: f64 = 1e-6;

#[derive(Debug)]
pub enum InventoryTransformationsError {
    NotFound {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for InventoryTransformationsError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for InventoryTransformationsError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for InventoryTransformationsError {
    fn from(value: BusinessClockError) -> Self {
        match value {
            BusinessClockError::InvalidTimezone => Self::PreconditionFailed {
                error_code: "TENANT_TIMEZONE_INVALID",
                message: "Tenant business timezone is unsupported".to_string(),
            },
            BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => {
                Self::Conflict {
                    error_code: "STALE_VERSION",
                    message: "Tenant business clock changed before transaction acquired"
                        .to_string(),
                    details: None,
                }
            }
            BusinessClockError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryLotsError> for InventoryTransformationsError {
    fn from(value: InventoryLotsError) -> Self {
        match value {
            InventoryLotsError::NotFound {
                error_code,
                message,
                details,
            } => Self::NotFound {
                error_code,
                message,
                details,
            },
            InventoryLotsError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code,
                message,
                details,
            },
            InventoryLotsError::Forbidden {
                error_code,
                message,
            } => Self::Forbidden {
                error_code,
                message,
            },
            InventoryLotsError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code,
                message,
                details,
            },
            InventoryLotsError::PreconditionFailed {
                error_code,
                message,
            } => Self::PreconditionFailed {
                error_code,
                message,
            },
            InventoryLotsError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryWriteError> for InventoryTransformationsError {
    fn from(value: InventoryWriteError) -> Self {
        match value {
            InventoryWriteError::NotFound(msg) => Self::NotFound {
                error_code: "NOT_FOUND",
                message: msg,
                details: None,
            },
            InventoryWriteError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: error_code.unwrap_or("BAD_REQUEST"),
                message,
                details,
            },
            InventoryWriteError::Forbidden {
                error_code,
                message,
            } => Self::Forbidden {
                error_code,
                message,
            },
            InventoryWriteError::Conflict {
                error_code,
                message,
            } => Self::Conflict {
                error_code,
                message,
                details: None,
            },
            InventoryWriteError::ValueInvalid(msg) => Self::BadRequest {
                error_code: "TRANSFORMATION_COST_OUT_OF_RANGE",
                message: msg,
                details: None,
            },
            InventoryWriteError::Db(e) => Self::Db(e),
        }
    }
}

// ============================================================================
// Math helpers
// ============================================================================

fn equal_quantity(left: f64, right: f64) -> bool {
    left.is_finite() && right.is_finite() && (left - right).abs() <= QUANTITY_EPSILON
}

fn settle_debited_balance(available: f64, requested: f64) -> f64 {
    let remainder = available - requested;
    if remainder.abs() <= QUANTITY_EPSILON {
        0.0
    } else {
        remainder
    }
}

fn round_transformation_money(value: f64) -> Result<f64, InventoryTransformationsError> {
    let Some(rounded) = try_round_money_to_safe_cents(value) else {
        return Err(InventoryTransformationsError::BadRequest {
            error_code: "TRANSFORMATION_COST_OUT_OF_RANGE",
            message: "Transformation cost is outside the exact supported cent range".to_string(),
            details: None,
        });
    };
    if rounded < 0.0 {
        return Err(InventoryTransformationsError::BadRequest {
            error_code: "TRANSFORMATION_COST_OUT_OF_RANGE",
            message: "Transformation cost is outside the exact supported cent range".to_string(),
            details: None,
        });
    }
    Ok(rounded)
}

/// Largest-remainder cent allocation matching `allocateCentsByWeights` in `lib/money.ts`.
pub fn allocate_cents_by_weights(total_cents: i64, weights: &[f64]) -> Option<Vec<i64>> {
    if total_cents.unsigned_abs() > 9_007_199_254_740_991
        || weights.iter().any(|w| !w.is_finite() || *w < 0.0)
    {
        return None;
    }
    if weights.is_empty() {
        return Some(Vec::new());
    }
    let sign: i64 = if total_cents < 0 { -1 } else { 1 };
    let amount = total_cents.unsigned_abs() as i64;
    let max_weight = weights.iter().copied().fold(0.0_f64, f64::max);
    let normalized: Vec<f64> = weights
        .iter()
        .map(|&w| {
            if max_weight > 0.0 {
                w / max_weight
            } else {
                1.0
            }
        })
        .collect();
    let normalized_total: f64 = normalized.iter().sum();
    if !normalized_total.is_finite() || normalized_total <= 0.0 {
        return None;
    }

    struct Share {
        index: usize,
        cents: i64,
        remainder: f64,
    }
    let mut shares: Vec<Share> = normalized
        .iter()
        .enumerate()
        .map(|(index, &w)| {
            let exact = (amount as f64 * w) / normalized_total;
            let cents = exact.floor() as i64;
            Share {
                index,
                cents,
                remainder: exact - (cents as f64),
            }
        })
        .collect();

    let sum_floor: i64 = shares.iter().map(|s| s.cents).sum();
    let leftover = amount - sum_floor;
    if leftover < 0 || (leftover as usize) > shares.len() {
        return None;
    }
    let mut order: Vec<usize> = (0..shares.len()).collect();
    order.sort_by(|&a, &b| {
        shares[b]
            .remainder
            .total_cmp(&shares[a].remainder)
            .then_with(|| shares[a].index.cmp(&shares[b].index))
    });
    for i in 0..(leftover as usize) {
        let idx = order[i % order.len()];
        shares[idx].cents += 1;
    }
    Some(shares.into_iter().map(|s| sign * s.cents).collect())
}

fn allocate_money_by_weights(
    total: f64,
    weights: &[f64],
) -> Result<Vec<f64>, InventoryTransformationsError> {
    let rounded_total = round_transformation_money(total)?;
    let total_cents = (rounded_total * 100.0).round() as i64;
    let cents = if weights.iter().any(|&w| w > 0.0) {
        allocate_cents_by_weights(total_cents, weights)
    } else {
        None
    };
    let Some(cents) = cents else {
        return Err(InventoryTransformationsError::BadRequest {
            error_code: "TRANSFORMATION_COST_OUT_OF_RANGE",
            message: "Transformation cost is outside the exact supported cent range".to_string(),
            details: None,
        });
    };
    cents
        .into_iter()
        .map(|c| round_transformation_money(c as f64 / 100.0))
        .collect()
}

// ============================================================================
// Read models: recipes & executions
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecipeInputLineRecord {
    pub id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: Option<String>,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub tracks_stock: bool,
    pub catalog_type: String,
    pub base_quantity: f64,
    pub position: i64,
    pub unit_id: Option<String>,
    pub unit_name: Option<String>,
    pub unit_abbreviation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecipeOutputLineRecord {
    pub id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: Option<String>,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub tracks_stock: bool,
    pub catalog_type: String,
    pub expected_base_quantity: f64,
    pub allocation_weight: f64,
    pub role: String,
    pub position: i64,
    pub unit_id: Option<String>,
    pub unit_name: Option<String>,
    pub unit_abbreviation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransformationRecipeRecord {
    pub id: String,
    pub tenant_id: String,
    pub site_id: Option<String>,
    pub site_name: Option<String>,
    pub name: String,
    pub kind: String,
    pub notes: Option<String>,
    pub is_active: bool,
    pub version: i64,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
    pub inputs: Vec<RecipeInputLineRecord>,
    pub outputs: Vec<RecipeOutputLineRecord>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListTransformationRecipesOutput {
    pub items: Vec<TransformationRecipeRecord>,
    pub has_more: bool,
}

fn load_recipe_inputs(
    conn: &Connection,
    tenant_id: &str,
    recipe_id: &str,
) -> Result<Vec<RecipeInputLineRecord>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT ri.id, ri.product_id, p.name, p.sku, p.tracks_lots, p.tracks_serials,
                p.tracks_stock, p.catalog_type, ri.base_quantity, ri.position,
                uxp.unit_id, u.name, u.abbreviation
         FROM inventory_transformation_recipe_inputs ri
         INNER JOIN products p ON p.id = ri.product_id AND p.tenant_id = ?1
         LEFT JOIN unit_x_product uxp ON uxp.product_id = ri.product_id AND uxp.is_base = 1
         LEFT JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1
         WHERE ri.tenant_id = ?1 AND ri.recipe_id = ?2
         ORDER BY ri.position ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, recipe_id], |r| {
            Ok(RecipeInputLineRecord {
                id: r.get(0)?,
                product_id: r.get(1)?,
                product_name: r.get(2)?,
                product_sku: r.get(3)?,
                tracks_lots: r.get::<_, i64>(4)? != 0,
                tracks_serials: r.get::<_, i64>(5)? != 0,
                tracks_stock: r.get::<_, i64>(6)? != 0,
                catalog_type: r.get(7)?,
                base_quantity: r.get(8)?,
                position: r.get(9)?,
                unit_id: r.get(10)?,
                unit_name: r.get(11)?,
                unit_abbreviation: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn load_recipe_outputs(
    conn: &Connection,
    tenant_id: &str,
    recipe_id: &str,
) -> Result<Vec<RecipeOutputLineRecord>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT ro.id, ro.product_id, p.name, p.sku, p.tracks_lots, p.tracks_serials,
                p.tracks_stock, p.catalog_type, ro.expected_base_quantity, ro.allocation_weight,
                ro.role, ro.position, uxp.unit_id, u.name, u.abbreviation
         FROM inventory_transformation_recipe_outputs ro
         INNER JOIN products p ON p.id = ro.product_id AND p.tenant_id = ?1
         LEFT JOIN unit_x_product uxp ON uxp.product_id = ro.product_id AND uxp.is_base = 1
         LEFT JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1
         WHERE ro.tenant_id = ?1 AND ro.recipe_id = ?2
         ORDER BY ro.position ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, recipe_id], |r| {
            Ok(RecipeOutputLineRecord {
                id: r.get(0)?,
                product_id: r.get(1)?,
                product_name: r.get(2)?,
                product_sku: r.get(3)?,
                tracks_lots: r.get::<_, i64>(4)? != 0,
                tracks_serials: r.get::<_, i64>(5)? != 0,
                tracks_stock: r.get::<_, i64>(6)? != 0,
                catalog_type: r.get(7)?,
                expected_base_quantity: r.get(8)?,
                allocation_weight: r.get(9)?,
                role: r.get(10)?,
                position: r.get(11)?,
                unit_id: r.get(12)?,
                unit_name: r.get(13)?,
                unit_abbreviation: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn get_transformation_recipe(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<TransformationRecipeRecord>, DbError> {
    let header = conn
        .query_row(
            "SELECT r.id, r.tenant_id, r.site_id, s.name, r.name, r.kind, r.notes,
                    r.is_active, r.version, r.created_by, r.created_at, r.updated_at
             FROM inventory_transformation_recipes r
             LEFT JOIN sites s ON s.id = r.site_id AND s.tenant_id = ?1
             WHERE r.tenant_id = ?1 AND r.id = ?2
             LIMIT 1",
            params![tenant_id, id],
            |r| {
                Ok(TransformationRecipeRecord {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    site_id: r.get(2)?,
                    site_name: r.get(3)?,
                    name: r.get(4)?,
                    kind: r.get(5)?,
                    notes: r.get(6)?,
                    is_active: r.get::<_, i64>(7)? != 0,
                    version: r.get(8)?,
                    created_by: r.get(9)?,
                    created_at: r.get(10)?,
                    updated_at: r.get(11)?,
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut rec) = header else {
        return Ok(None);
    };
    rec.inputs = load_recipe_inputs(conn, tenant_id, id)?;
    rec.outputs = load_recipe_outputs(conn, tenant_id, id)?;
    Ok(Some(rec))
}

pub fn list_transformation_recipes(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    active_only: bool,
    limit: i64,
    q: Option<&str>,
) -> Result<ListTransformationRecipesOutput, DbError> {
    let clamped_limit = limit.clamp(1, 200);
    let mut sql = String::from(
        "SELECT r.id, r.tenant_id, r.site_id, s.name, r.name, r.kind, r.notes,
                r.is_active, r.version, r.created_by, r.created_at, r.updated_at
         FROM inventory_transformation_recipes r
         LEFT JOIN sites s ON s.id = r.site_id AND s.tenant_id = ?1
         WHERE r.tenant_id = ?1",
    );
    let mut p: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if active_only {
        sql.push_str(" AND r.is_active = 1");
    }
    if let Some(sid) = site_id {
        p.push(SqlValue::Text(sid.to_string()));
        sql.push_str(&format!(
            " AND (r.site_id IS NULL OR r.site_id = ?{})",
            p.len()
        ));
    }
    if let Some(query) = q.map(str::trim).filter(|s| !s.is_empty()) {
        p.push(SqlValue::Text(query.to_string()));
        sql.push_str(&format!(
            " AND instr(lower(r.name), lower(?{})) > 0",
            p.len()
        ));
    }
    p.push(SqlValue::Integer(clamped_limit + 1));
    sql.push_str(&format!(" ORDER BY r.name ASC LIMIT ?{}", p.len()));

    let mut stmt = conn.prepare(&sql)?;
    let mut candidates: Vec<TransformationRecipeRecord> = stmt
        .query_map(params_from_iter(p.iter()), |r| {
            Ok(TransformationRecipeRecord {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                site_name: r.get(3)?,
                name: r.get(4)?,
                kind: r.get(5)?,
                notes: r.get(6)?,
                is_active: r.get::<_, i64>(7)? != 0,
                version: r.get(8)?,
                created_by: r.get(9)?,
                created_at: r.get(10)?,
                updated_at: r.get(11)?,
                inputs: Vec::new(),
                outputs: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (candidates.len() as i64) > clamped_limit;
    candidates.truncate(clamped_limit as usize);
    if !candidates.is_empty() {
        let placeholders = (0..candidates.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut bind_params: Vec<rusqlite::types::Value> = Vec::with_capacity(candidates.len() + 1);
        bind_params.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        for rec in &candidates {
            bind_params.push(rusqlite::types::Value::Text(rec.id.clone()));
        }

        let inputs_sql = format!(
            "SELECT ri.recipe_id, ri.id, ri.product_id, p.name, p.sku, p.tracks_lots,
                    p.tracks_serials, p.tracks_stock, p.catalog_type, ri.base_quantity,
                    ri.position, uxp.unit_id, u.name, u.abbreviation
             FROM inventory_transformation_recipe_inputs ri
             INNER JOIN products p ON p.id = ri.product_id AND p.tenant_id = ?1
             LEFT JOIN unit_x_product uxp ON uxp.product_id = ri.product_id AND uxp.is_base = 1
             LEFT JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1
             WHERE ri.tenant_id = ?1 AND ri.recipe_id IN ({placeholders})
             ORDER BY ri.recipe_id ASC, ri.position ASC"
        );
        let mut inputs_by_recipe: HashMap<String, Vec<RecipeInputLineRecord>> = HashMap::new();
        {
            let mut stmt = conn.prepare(&inputs_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(bind_params.iter()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    RecipeInputLineRecord {
                        id: r.get(1)?,
                        product_id: r.get(2)?,
                        product_name: r.get(3)?,
                        product_sku: r.get(4)?,
                        tracks_lots: r.get::<_, i64>(5)? != 0,
                        tracks_serials: r.get::<_, i64>(6)? != 0,
                        tracks_stock: r.get::<_, i64>(7)? != 0,
                        catalog_type: r.get(8)?,
                        base_quantity: r.get(9)?,
                        position: r.get(10)?,
                        unit_id: r.get(11)?,
                        unit_name: r.get(12)?,
                        unit_abbreviation: r.get(13)?,
                    },
                ))
            })?;
            for row in rows {
                let (rid, item) = row?;
                inputs_by_recipe.entry(rid).or_default().push(item);
            }
        }

        let outputs_sql = format!(
            "SELECT ro.recipe_id, ro.id, ro.product_id, p.name, p.sku, p.tracks_lots,
                    p.tracks_serials, p.tracks_stock, p.catalog_type, ro.expected_base_quantity,
                    ro.allocation_weight, ro.role, ro.position, uxp.unit_id, u.name, u.abbreviation
             FROM inventory_transformation_recipe_outputs ro
             INNER JOIN products p ON p.id = ro.product_id AND p.tenant_id = ?1
             LEFT JOIN unit_x_product uxp ON uxp.product_id = ro.product_id AND uxp.is_base = 1
             LEFT JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1
             WHERE ro.tenant_id = ?1 AND ro.recipe_id IN ({placeholders})
             ORDER BY ro.recipe_id ASC, ro.position ASC"
        );
        let mut outputs_by_recipe: HashMap<String, Vec<RecipeOutputLineRecord>> = HashMap::new();
        {
            let mut stmt = conn.prepare(&outputs_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(bind_params.iter()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    RecipeOutputLineRecord {
                        id: r.get(1)?,
                        product_id: r.get(2)?,
                        product_name: r.get(3)?,
                        product_sku: r.get(4)?,
                        tracks_lots: r.get::<_, i64>(5)? != 0,
                        tracks_serials: r.get::<_, i64>(6)? != 0,
                        tracks_stock: r.get::<_, i64>(7)? != 0,
                        catalog_type: r.get(8)?,
                        expected_base_quantity: r.get(9)?,
                        allocation_weight: r.get(10)?,
                        role: r.get(11)?,
                        position: r.get(12)?,
                        unit_id: r.get(13)?,
                        unit_name: r.get(14)?,
                        unit_abbreviation: r.get(15)?,
                    },
                ))
            })?;
            for row in rows {
                let (rid, item) = row?;
                outputs_by_recipe.entry(rid).or_default().push(item);
            }
        }

        for rec in &mut candidates {
            if let Some(items) = inputs_by_recipe.remove(&rec.id) {
                rec.inputs = items;
            }
            if let Some(items) = outputs_by_recipe.remove(&rec.id) {
                rec.outputs = items;
            }
        }
    }
    Ok(ListTransformationRecipesOutput {
        items: candidates,
        has_more,
    })
}

fn get_transformation_recipe_sync_aggregate(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<Value>, DbError> {
    let header = conn
        .query_row(
            "SELECT id, tenant_id, site_id, name, kind, notes, is_active, version,
                    created_by, sync_status, sync_version, created_at, updated_at
             FROM inventory_transformation_recipes
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| {
                Ok(json!({
                    "aggregateVersion": 1,
                    "id": r.get::<_, String>(0)?,
                    "tenantId": r.get::<_, String>(1)?,
                    "siteId": r.get::<_, Option<String>>(2)?,
                    "name": r.get::<_, String>(3)?,
                    "kind": r.get::<_, String>(4)?,
                    "notes": r.get::<_, Option<String>>(5)?,
                    "isActive": r.get::<_, i64>(6)? != 0,
                    "version": r.get::<_, i64>(7)?,
                    "createdBy": r.get::<_, String>(8)?,
                    "syncStatus": r.get::<_, Option<String>>(9)?,
                    "syncVersion": r.get::<_, Option<i64>>(10)?,
                    "createdAt": r.get::<_, String>(11)?,
                    "updatedAt": r.get::<_, String>(12)?,
                }))
            },
        )
        .optional()?;
    let Some(mut agg) = header else {
        return Ok(None);
    };
    let mut in_stmt = conn.prepare(
        "SELECT id, tenant_id, recipe_id, product_id, base_quantity, position
         FROM inventory_transformation_recipe_inputs
         WHERE tenant_id = ?1 AND recipe_id = ?2
         ORDER BY position ASC",
    )?;
    let inputs: Vec<Value> = in_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "recipeId": r.get::<_, String>(2)?,
                "productId": r.get::<_, String>(3)?,
                "baseQuantity": r.get::<_, f64>(4)?,
                "position": r.get::<_, i64>(5)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out_stmt = conn.prepare(
        "SELECT id, tenant_id, recipe_id, product_id, expected_base_quantity, allocation_weight, role, position
         FROM inventory_transformation_recipe_outputs
         WHERE tenant_id = ?1 AND recipe_id = ?2
         ORDER BY position ASC",
    )?;
    let outputs: Vec<Value> = out_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "recipeId": r.get::<_, String>(2)?,
                "productId": r.get::<_, String>(3)?,
                "expectedBaseQuantity": r.get::<_, f64>(4)?,
                "allocationWeight": r.get::<_, f64>(5)?,
                "role": r.get::<_, String>(6)?,
                "position": r.get::<_, i64>(7)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if let Some(obj) = agg.as_object_mut() {
        obj.insert("inputs".into(), Value::Array(inputs));
        obj.insert("outputs".into(), Value::Array(outputs));
    }
    Ok(Some(agg))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransformationInputRecord {
    pub id: String,
    pub recipe_input_id: Option<String>,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: Option<String>,
    pub lot_id: Option<String>,
    pub lot_number: Option<String>,
    pub expires_at: Option<String>,
    pub source_status: Option<String>,
    pub base_quantity: f64,
    pub unit_cost: f64,
    pub total_cost: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransformationOutputRecord {
    pub id: String,
    pub recipe_output_id: Option<String>,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: Option<String>,
    pub lot_id: Option<String>,
    pub lot_number: Option<String>,
    pub expires_at: Option<String>,
    pub role: String,
    pub base_quantity: f64,
    pub allocation_weight: f64,
    pub allocated_cost: f64,
    pub unit_cost: f64,
    pub previous_product_cost: f64,
    pub previous_product_initial_cost: f64,
    pub resulting_product_cost: f64,
    pub resulting_product_initial_cost: f64,
    pub resulting_product_sync_version: i64,
    pub resulting_balance_version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransformationWasteRecord {
    pub id: String,
    pub transformation_input_id: String,
    pub base_quantity: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryTransformationDetail {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub site_name: String,
    pub recipe_id: Option<String>,
    pub recipe_name_snapshot: String,
    pub kind_snapshot: String,
    pub status: String,
    pub total_input_cost: f64,
    pub total_output_cost: f64,
    pub notes: Option<String>,
    pub executed_by: String,
    pub executed_by_name: String,
    pub voided_by: Option<String>,
    pub voided_at: Option<String>,
    pub void_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub inputs: Vec<TransformationInputRecord>,
    pub outputs: Vec<TransformationOutputRecord>,
    pub waste: Vec<TransformationWasteRecord>,
}

pub fn get_inventory_transformation(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<InventoryTransformationDetail>, DbError> {
    let header = conn
        .query_row(
            "SELECT t.id, t.tenant_id, t.site_id, s.name, t.recipe_id, t.recipe_name_snapshot,
                    t.kind_snapshot, t.status, t.total_input_cost, t.total_output_cost,
                    t.notes, t.executed_by, u.name, t.voided_by, t.voided_at, t.void_reason,
                    t.created_at, t.updated_at
             FROM inventory_transformations t
             INNER JOIN sites s ON s.id = t.site_id AND s.tenant_id = ?1
             INNER JOIN users u ON u.id = t.executed_by AND u.tenant_id = ?1
             WHERE t.tenant_id = ?1 AND t.id = ?2
             LIMIT 1",
            params![tenant_id, id],
            |r| {
                Ok(InventoryTransformationDetail {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    site_id: r.get(2)?,
                    site_name: r.get(3)?,
                    recipe_id: r.get(4)?,
                    recipe_name_snapshot: r.get(5)?,
                    kind_snapshot: r.get(6)?,
                    status: r.get(7)?,
                    total_input_cost: r.get(8)?,
                    total_output_cost: r.get(9)?,
                    notes: r.get(10)?,
                    executed_by: r.get(11)?,
                    executed_by_name: r.get(12)?,
                    voided_by: r.get(13)?,
                    voided_at: r.get(14)?,
                    void_reason: r.get(15)?,
                    created_at: r.get(16)?,
                    updated_at: r.get(17)?,
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    waste: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut detail) = header else {
        return Ok(None);
    };

    let mut in_stmt = conn.prepare(
        "SELECT ti.id, ti.recipe_input_id, ti.product_id, p.name, p.sku,
                ti.lot_id, ti.lot_number_snapshot, ti.expires_at_snapshot,
                ti.source_status_snapshot, ti.base_quantity, ti.unit_cost, ti.total_cost
         FROM inventory_transformation_inputs ti
         INNER JOIN products p ON p.id = ti.product_id AND p.tenant_id = ?1
         WHERE ti.tenant_id = ?1 AND ti.transformation_id = ?2
         ORDER BY ti.created_at ASC",
    )?;
    detail.inputs = in_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(TransformationInputRecord {
                id: r.get(0)?,
                recipe_input_id: r.get(1)?,
                product_id: r.get(2)?,
                product_name: r.get(3)?,
                product_sku: r.get(4)?,
                lot_id: r.get(5)?,
                lot_number: r.get(6)?,
                expires_at: r.get(7)?,
                source_status: r.get(8)?,
                base_quantity: r.get(9)?,
                unit_cost: r.get(10)?,
                total_cost: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out_stmt = conn.prepare(
        "SELECT to_.id, to_.recipe_output_id, to_.product_id, p.name, p.sku,
                to_.lot_id, to_.lot_number_snapshot, to_.expires_at_snapshot,
                to_.role, to_.base_quantity, to_.allocation_weight, to_.allocated_cost,
                to_.unit_cost, to_.previous_product_cost, to_.previous_product_initial_cost,
                to_.resulting_product_cost, to_.resulting_product_initial_cost,
                to_.resulting_product_sync_version, to_.resulting_balance_version
         FROM inventory_transformation_outputs to_
         INNER JOIN products p ON p.id = to_.product_id AND p.tenant_id = ?1
         WHERE to_.tenant_id = ?1 AND to_.transformation_id = ?2
         ORDER BY to_.created_at ASC",
    )?;
    detail.outputs = out_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(TransformationOutputRecord {
                id: r.get(0)?,
                recipe_output_id: r.get(1)?,
                product_id: r.get(2)?,
                product_name: r.get(3)?,
                product_sku: r.get(4)?,
                lot_id: r.get(5)?,
                lot_number: r.get(6)?,
                expires_at: r.get(7)?,
                role: r.get(8)?,
                base_quantity: r.get(9)?,
                allocation_weight: r.get(10)?,
                allocated_cost: r.get(11)?,
                unit_cost: r.get(12)?,
                previous_product_cost: r.get(13)?,
                previous_product_initial_cost: r.get(14)?,
                resulting_product_cost: r.get(15)?,
                resulting_product_initial_cost: r.get(16)?,
                resulting_product_sync_version: r.get(17)?,
                resulting_balance_version: r.get(18)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut waste_stmt = conn.prepare(
        "SELECT id, transformation_input_id, base_quantity, reason
         FROM inventory_transformation_waste
         WHERE tenant_id = ?1 AND transformation_id = ?2
         ORDER BY created_at ASC",
    )?;
    detail.waste = waste_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(TransformationWasteRecord {
                id: r.get(0)?,
                transformation_input_id: r.get(1)?,
                base_quantity: r.get(2)?,
                reason: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Some(detail))
}

fn get_inventory_transformation_sync_aggregate(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<Value>, DbError> {
    let header = conn
        .query_row(
            "SELECT id, tenant_id, site_id, recipe_id, recipe_name_snapshot, kind_snapshot,
                    status, total_input_cost, total_output_cost, notes, executed_by,
                    voided_by, voided_at, void_reason, sync_status, sync_version,
                    created_at, updated_at
             FROM inventory_transformations
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| {
                Ok(json!({
                    "aggregateVersion": 1,
                    "id": r.get::<_, String>(0)?,
                    "tenantId": r.get::<_, String>(1)?,
                    "siteId": r.get::<_, String>(2)?,
                    "recipeId": r.get::<_, Option<String>>(3)?,
                    "recipeNameSnapshot": r.get::<_, String>(4)?,
                    "kindSnapshot": r.get::<_, String>(5)?,
                    "status": r.get::<_, String>(6)?,
                    "totalInputCost": r.get::<_, f64>(7)?,
                    "totalOutputCost": r.get::<_, f64>(8)?,
                    "notes": r.get::<_, Option<String>>(9)?,
                    "executedBy": r.get::<_, String>(10)?,
                    "voidedBy": r.get::<_, Option<String>>(11)?,
                    "voidedAt": r.get::<_, Option<String>>(12)?,
                    "voidReason": r.get::<_, Option<String>>(13)?,
                    "syncStatus": r.get::<_, Option<String>>(14)?,
                    "syncVersion": r.get::<_, Option<i64>>(15)?,
                    "createdAt": r.get::<_, String>(16)?,
                    "updatedAt": r.get::<_, String>(17)?,
                }))
            },
        )
        .optional()?;
    let Some(mut agg) = header else {
        return Ok(None);
    };

    let mut in_stmt = conn.prepare(
        "SELECT id, tenant_id, transformation_id, recipe_input_id, product_id, lot_id,
                lot_number_snapshot, expires_at_snapshot, source_status_snapshot,
                base_quantity, unit_cost, total_cost, created_at
         FROM inventory_transformation_inputs
         WHERE tenant_id = ?1 AND transformation_id = ?2
         ORDER BY created_at ASC, id ASC",
    )?;
    let inputs: Vec<Value> = in_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "transformationId": r.get::<_, String>(2)?,
                "recipeInputId": r.get::<_, Option<String>>(3)?,
                "productId": r.get::<_, String>(4)?,
                "lotId": r.get::<_, Option<String>>(5)?,
                "lotNumberSnapshot": r.get::<_, Option<String>>(6)?,
                "expiresAtSnapshot": r.get::<_, Option<String>>(7)?,
                "sourceStatusSnapshot": r.get::<_, Option<String>>(8)?,
                "baseQuantity": r.get::<_, f64>(9)?,
                "unitCost": r.get::<_, f64>(10)?,
                "totalCost": r.get::<_, f64>(11)?,
                "createdAt": r.get::<_, String>(12)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out_stmt = conn.prepare(
        "SELECT id, tenant_id, transformation_id, recipe_output_id, product_id, lot_id,
                lot_number_snapshot, expires_at_snapshot, role, base_quantity, allocation_weight,
                allocated_cost, unit_cost, previous_product_cost, previous_product_initial_cost,
                resulting_product_cost, resulting_product_initial_cost,
                resulting_product_sync_version, resulting_balance_version,
                resulting_valuation_version, created_at
         FROM inventory_transformation_outputs
         WHERE tenant_id = ?1 AND transformation_id = ?2
         ORDER BY created_at ASC, id ASC",
    )?;
    let outputs: Vec<Value> = out_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "transformationId": r.get::<_, String>(2)?,
                "recipeOutputId": r.get::<_, Option<String>>(3)?,
                "productId": r.get::<_, String>(4)?,
                "lotId": r.get::<_, Option<String>>(5)?,
                "lotNumberSnapshot": r.get::<_, Option<String>>(6)?,
                "expiresAtSnapshot": r.get::<_, Option<String>>(7)?,
                "role": r.get::<_, String>(8)?,
                "baseQuantity": r.get::<_, f64>(9)?,
                "allocationWeight": r.get::<_, f64>(10)?,
                "allocatedCost": r.get::<_, f64>(11)?,
                "unitCost": r.get::<_, f64>(12)?,
                "previousProductCost": r.get::<_, f64>(13)?,
                "previousProductInitialCost": r.get::<_, f64>(14)?,
                "resultingProductCost": r.get::<_, f64>(15)?,
                "resultingProductInitialCost": r.get::<_, f64>(16)?,
                "resultingProductSyncVersion": r.get::<_, i64>(17)?,
                "resultingBalanceVersion": r.get::<_, i64>(18)?,
                "resultingValuationVersion": r.get::<_, Option<i64>>(19)?,
                "createdAt": r.get::<_, String>(20)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut waste_stmt = conn.prepare(
        "SELECT id, tenant_id, transformation_id, transformation_input_id, base_quantity, reason, created_at
         FROM inventory_transformation_waste
         WHERE tenant_id = ?1 AND transformation_id = ?2
         ORDER BY created_at ASC, id ASC",
    )?;
    let waste: Vec<Value> = waste_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "transformationId": r.get::<_, String>(2)?,
                "transformationInputId": r.get::<_, String>(3)?,
                "baseQuantity": r.get::<_, f64>(4)?,
                "reason": r.get::<_, String>(5)?,
                "createdAt": r.get::<_, String>(6)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if let Some(obj) = agg.as_object_mut() {
        obj.insert("inputs".into(), Value::Array(inputs));
        obj.insert("outputs".into(), Value::Array(outputs));
        obj.insert("waste".into(), Value::Array(waste));
    }
    Ok(Some(agg))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryTransformationListItem {
    pub id: String,
    pub site_id: String,
    pub site_name: String,
    pub recipe_id: Option<String>,
    pub recipe_name_snapshot: String,
    pub kind_snapshot: String,
    pub status: String,
    pub total_input_cost: f64,
    pub total_output_cost: f64,
    pub executed_by: String,
    pub executed_by_name: String,
    pub voided_at: Option<String>,
    pub created_at: String,
    pub input_count: i64,
    pub output_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListInventoryTransformationsOutput {
    pub items: Vec<InventoryTransformationListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

pub fn list_inventory_transformations(
    conn: &Connection,
    tenant_id: &str,
    page: i64,
    per_page: i64,
    site_id: Option<&str>,
    recipe_id: Option<&str>,
    status: Option<&str>,
) -> Result<ListInventoryTransformationsOutput, DbError> {
    let mut where_clause = String::from("t.tenant_id = ?1");
    let mut p: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(sid) = site_id {
        p.push(SqlValue::Text(sid.to_string()));
        where_clause.push_str(&format!(" AND t.site_id = ?{}", p.len()));
    }
    if let Some(rid) = recipe_id {
        p.push(SqlValue::Text(rid.to_string()));
        where_clause.push_str(&format!(" AND t.recipe_id = ?{}", p.len()));
    }
    if let Some(st) = status {
        p.push(SqlValue::Text(st.to_string()));
        where_clause.push_str(&format!(" AND t.status = ?{}", p.len()));
    }

    let total_items: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM inventory_transformations t WHERE {where_clause}"),
        params_from_iter(p.iter()),
        |r| r.get(0),
    )?;
    let offset = (page - 1) * per_page;
    p.push(SqlValue::Integer(per_page));
    let lim_idx = p.len();
    p.push(SqlValue::Integer(offset));
    let off_idx = p.len();

    let sql = format!(
        "SELECT t.id, t.site_id, s.name, t.recipe_id, t.recipe_name_snapshot,
                t.kind_snapshot, t.status, t.total_input_cost, t.total_output_cost,
                t.executed_by, u.name, t.voided_at, t.created_at,
                (SELECT COUNT(*) FROM inventory_transformation_inputs ti
                  WHERE ti.tenant_id = ?1 AND ti.transformation_id = t.id) AS input_count,
                (SELECT COUNT(*) FROM inventory_transformation_outputs to_
                  WHERE to_.tenant_id = ?1 AND to_.transformation_id = t.id) AS output_count
         FROM inventory_transformations t
         INNER JOIN sites s ON s.id = t.site_id AND s.tenant_id = ?1
         INNER JOIN users u ON u.id = t.executed_by AND u.tenant_id = ?1
         WHERE {where_clause}
         ORDER BY t.created_at DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let items: Vec<InventoryTransformationListItem> = stmt
        .query_map(params_from_iter(p.iter()), |r| {
            Ok(InventoryTransformationListItem {
                id: r.get(0)?,
                site_id: r.get(1)?,
                site_name: r.get(2)?,
                recipe_id: r.get(3)?,
                recipe_name_snapshot: r.get(4)?,
                kind_snapshot: r.get(5)?,
                status: r.get(6)?,
                total_input_cost: r.get(7)?,
                total_output_cost: r.get(8)?,
                executed_by: r.get(9)?,
                executed_by_name: r.get(10)?,
                voided_at: r.get(11)?,
                created_at: r.get(12)?,
                input_count: r.get(13)?,
                output_count: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + per_page - 1) / per_page
    };
    Ok(ListInventoryTransformationsOutput {
        items,
        page,
        per_page,
        total_items,
        total_pages,
    })
}

// ============================================================================
// Recipe create & update
// ============================================================================

#[derive(Debug, Clone)]
pub struct RecipeInputLineSpec {
    pub product_id: String,
    pub base_quantity: f64,
}

#[derive(Debug, Clone)]
pub struct RecipeOutputLineSpec {
    pub product_id: String,
    pub expected_base_quantity: f64,
    pub allocation_weight: f64,
    pub role: String,
}

#[derive(Debug, Clone)]
pub struct RecipeBodyInput {
    pub site_id: Option<String>,
    pub name: String,
    pub kind: String,
    pub notes: Option<String>,
    pub is_active: Option<bool>,
    pub inputs: Vec<RecipeInputLineSpec>,
    pub outputs: Vec<RecipeOutputLineSpec>,
}

fn assert_transformation_excludes_pharmacy_products(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_ids: &[String],
) -> Result<(), InventoryTransformationsError> {
    for pid in product_ids {
        let found: Option<String> = tx
            .query_row(
                "SELECT product_id FROM pharmacy_product_profiles
                 WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                params![tenant_id, pid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(regulated) = found {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_PHARMACY_UNSUPPORTED",
                message:
                    "Pharmacy products require a regulated compounding or repackaging workflow"
                        .to_string(),
                details: Some(json!({ "productId": regulated })),
            });
        }
    }
    Ok(())
}

fn validate_recipe_references(
    tx: &Transaction<'_>,
    tenant_id: &str,
    body: &RecipeBodyInput,
) -> Result<(), InventoryTransformationsError> {
    let mut in_seen = HashSet::new();
    for line in &body.inputs {
        if !in_seen.insert(line.product_id.as_str()) {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_RECIPE_DUPLICATE_PRODUCT",
                message: "A recipe cannot repeat a product within inputs or outputs".to_string(),
                details: None,
            });
        }
    }
    let mut out_seen = HashSet::new();
    for line in &body.outputs {
        if !out_seen.insert(line.product_id.as_str()) {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_RECIPE_DUPLICATE_PRODUCT",
                message: "A recipe cannot repeat a product within inputs or outputs".to_string(),
                details: None,
            });
        }
    }

    if let Some(ref sid) = body.site_id {
        let active: Option<i64> = tx
            .query_row(
                "SELECT is_active FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, sid],
                |r| r.get(0),
            )
            .optional()?;
        if !matches!(active, Some(v) if v != 0) {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_SITE_NOT_FOUND",
                message: "Transformation site was not found or is inactive".to_string(),
                details: None,
            });
        }
    }

    let mut all_pids = Vec::new();
    let mut seen_all = HashSet::new();
    for pid in body
        .inputs
        .iter()
        .map(|l| &l.product_id)
        .chain(body.outputs.iter().map(|l| &l.product_id))
    {
        if seen_all.insert(pid.as_str()) {
            all_pids.push(pid.clone());
        }
    }
    assert_transformation_excludes_pharmacy_products(tx, tenant_id, &all_pids)?;

    for pid in &all_pids {
        let prod: Option<(bool, bool, bool, String)> = tx
            .query_row(
                "SELECT is_active, tracks_stock, tracks_serials, catalog_type
                 FROM products WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, pid],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? != 0,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                        r.get(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((is_active, tracks_stock, tracks_serials, catalog_type)) = prod else {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_PRODUCT_NOT_FOUND",
                message: "Recipe products must be active stock-managed catalog items".to_string(),
                details: Some(json!({ "productId": pid })),
            });
        };
        if !is_active || !tracks_stock || catalog_type == "variant_parent" {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_PRODUCT_NOT_FOUND",
                message: "Recipe products must be active stock-managed catalog items".to_string(),
                details: Some(json!({ "productId": pid })),
            });
        }
        if tracks_serials {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_SERIAL_UNSUPPORTED",
                message: "Serialized products are not supported by inventory transformations"
                    .to_string(),
                details: Some(json!({ "productId": pid })),
            });
        }
    }
    Ok(())
}

fn insert_recipe_lines(
    tx: &Transaction<'_>,
    tenant_id: &str,
    recipe_id: &str,
    body: &RecipeBodyInput,
) -> Result<(), DbError> {
    for (pos, line) in body.inputs.iter().enumerate() {
        tx.execute(
            "INSERT INTO inventory_transformation_recipe_inputs
                (id, tenant_id, recipe_id, product_id, base_quantity, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                nanoid_21(),
                tenant_id,
                recipe_id,
                line.product_id,
                line.base_quantity,
                pos as i64,
            ],
        )?;
    }
    for (pos, line) in body.outputs.iter().enumerate() {
        tx.execute(
            "INSERT INTO inventory_transformation_recipe_outputs
                (id, tenant_id, recipe_id, product_id, expected_base_quantity, allocation_weight, role, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                nanoid_21(),
                tenant_id,
                recipe_id,
                line.product_id,
                line.expected_base_quantity,
                line.allocation_weight,
                line.role,
                pos as i64,
            ],
        )?;
    }
    Ok(())
}

fn map_recipe_unique_err(err: rusqlite::Error) -> InventoryTransformationsError {
    let msg = err.to_string();
    if msg.contains("UNIQUE constraint failed: inventory_transformation_recipes.") {
        InventoryTransformationsError::Conflict {
            error_code: "TRANSFORMATION_RECIPE_NAME_DUPLICATE",
            message: "A transformation recipe already uses this name in the selected scope"
                .to_string(),
            details: None,
        }
    } else {
        InventoryTransformationsError::from(err)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn create_transformation_recipe(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    device_id: &str,
    meta: &LotCommandMeta<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    input: &RecipeBodyInput,
) -> Result<TransformationRecipeRecord, InventoryTransformationsError> {
    let id = nanoid_21();
    let now = now_iso_utc();
    let trimmed_name = input.name.trim().to_string();
    let trimmed_notes = input
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let is_active = input.is_active.unwrap_or(true);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    validate_recipe_references(&tx, tenant_id, input)?;

    tx.execute(
        "INSERT INTO inventory_transformation_recipes (
            id, tenant_id, site_id, name, kind, notes, is_active, version,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, 'pending', 1, ?9, ?9)",
        params![
            id,
            tenant_id,
            input.site_id,
            trimmed_name,
            input.kind,
            trimmed_notes,
            if is_active { 1 } else { 0 },
            actor_id,
            now,
        ],
    )
    .map_err(map_recipe_unique_err)?;
    insert_recipe_lines(&tx, tenant_id, &id, input)?;

    let after_val = json!({
        "name": trimmed_name,
        "kind": input.kind,
        "siteId": input.site_id,
        "inputCount": input.inputs.len(),
        "outputCount": input.outputs.len(),
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "inventory.transformation.recipe.create",
            resource_type: "inventory_transformation_recipe",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            created_at: None,
        },
    )?;

    let sync_agg = get_transformation_recipe_sync_aggregate(&tx, tenant_id, &id)?
        .ok_or_else(|| DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows))?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
            entity_type: "inventory_transformation_recipes",
            entity_id: &id,
            operation: "create",
            data: &sync_agg,
        },
    )?;

    let result = get_transformation_recipe(&tx, tenant_id, &id)?
        .ok_or_else(|| DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows))?;
    let result_json = serde_json::to_value(&result).unwrap_or(Value::Null);
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_json,
    )?;
    tx.commit()?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn update_transformation_recipe(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    device_id: &str,
    meta: &LotCommandMeta<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    id: &str,
    version: i64,
    input: &RecipeBodyInput,
) -> Result<TransformationRecipeRecord, InventoryTransformationsError> {
    let now = now_iso_utc();
    let trimmed_name = input.name.trim().to_string();
    let trimmed_notes = input
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    struct ExistingRecipe {
        name: String,
        kind: String,
        site_id: Option<String>,
        is_active: bool,
        version: i64,
        sync_version: Option<i64>,
    }
    let existing = tx
        .query_row(
            "SELECT name, kind, site_id, is_active, version, sync_version
             FROM inventory_transformation_recipes
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| {
                Ok(ExistingRecipe {
                    name: r.get(0)?,
                    kind: r.get(1)?,
                    site_id: r.get(2)?,
                    is_active: r.get::<_, i64>(3)? != 0,
                    version: r.get(4)?,
                    sync_version: r.get(5)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| InventoryTransformationsError::NotFound {
            error_code: "TRANSFORMATION_RECIPE_NOT_FOUND",
            message: "Transformation recipe was not found".to_string(),
            details: None,
        })?;

    validate_recipe_references(&tx, tenant_id, input)?;
    let next_active = input.is_active.unwrap_or(existing.is_active);
    let next_version = existing.version + 1;
    let next_sv = existing.sync_version.unwrap_or(0) + 1;
    let changed = tx
        .execute(
            "UPDATE inventory_transformation_recipes
             SET site_id = ?1,
                 name = ?2,
                 kind = ?3,
                 notes = ?4,
                 is_active = ?5,
                 version = ?6,
                 sync_status = 'pending',
                 sync_version = ?7,
                 updated_at = ?8
             WHERE tenant_id = ?9 AND id = ?10 AND version = ?11",
            params![
                input.site_id,
                trimmed_name,
                input.kind,
                trimmed_notes,
                if next_active { 1 } else { 0 },
                next_version,
                next_sv,
                now,
                tenant_id,
                id,
                version,
            ],
        )
        .map_err(map_recipe_unique_err)?;
    if changed != 1 {
        return Err(InventoryTransformationsError::Conflict {
            error_code: "TRANSFORMATION_RECIPE_STALE_VERSION",
            message: "Transformation recipe changed after it was loaded".to_string(),
            details: Some(json!({ "id": id, "suppliedVersion": version })),
        });
    }

    tx.execute(
        "DELETE FROM inventory_transformation_recipe_inputs WHERE tenant_id = ?1 AND recipe_id = ?2",
        params![tenant_id, id],
    )?;
    tx.execute(
        "DELETE FROM inventory_transformation_recipe_outputs WHERE tenant_id = ?1 AND recipe_id = ?2",
        params![tenant_id, id],
    )?;
    insert_recipe_lines(&tx, tenant_id, id, input)?;

    let before_val = json!({
        "name": existing.name,
        "kind": existing.kind,
        "siteId": existing.site_id,
        "isActive": existing.is_active,
        "version": existing.version,
    });
    let after_val = json!({
        "name": trimmed_name,
        "kind": input.kind,
        "siteId": input.site_id,
        "isActive": next_active,
        "version": next_version,
        "inputCount": input.inputs.len(),
        "outputCount": input.outputs.len(),
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "inventory.transformation.recipe.update",
            resource_type: "inventory_transformation_recipe",
            resource_id: id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            created_at: None,
        },
    )?;

    let sync_agg = get_transformation_recipe_sync_aggregate(&tx, tenant_id, id)?
        .ok_or_else(|| DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows))?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
            entity_type: "inventory_transformation_recipes",
            entity_id: id,
            operation: "update",
            data: &sync_agg,
        },
    )?;

    let result = get_transformation_recipe(&tx, tenant_id, id)?
        .ok_or_else(|| DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows))?;
    let result_json = serde_json::to_value(&result).unwrap_or(Value::Null);
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_json,
    )?;
    tx.commit()?;
    Ok(result)
}

// ============================================================================
// Execute transformation
// ============================================================================

#[derive(Debug, Clone)]
pub struct ExecLotAllocationInput {
    pub lot_id: String,
    pub base_quantity: f64,
}

#[derive(Debug, Clone)]
pub struct ExecInputLine {
    pub recipe_input_id: String,
    pub base_quantity: f64,
    pub lot_allocations: Option<Vec<ExecLotAllocationInput>>,
}

#[derive(Debug, Clone)]
pub struct ExecOutputLotSpec {
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExecOutputLine {
    pub recipe_output_id: String,
    pub base_quantity: f64,
    pub allocation_weight: Option<f64>,
    pub lot: Option<ExecOutputLotSpec>,
}

#[derive(Debug, Clone)]
pub struct ExecWasteLine {
    pub recipe_input_id: String,
    pub lot_id: Option<String>,
    pub base_quantity: f64,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct ExecuteTransformationInput {
    pub recipe_id: String,
    pub site_id: String,
    pub notes: Option<String>,
    pub inputs: Vec<ExecInputLine>,
    pub outputs: Vec<ExecOutputLine>,
    pub waste: Vec<ExecWasteLine>,
}

fn assert_exact_ids(
    actual: &[&str],
    expected: &[&str],
    error_code: &'static str,
) -> Result<(), InventoryTransformationsError> {
    let unique: HashSet<&str> = actual.iter().copied().collect();
    if actual.len() != expected.len()
        || unique.len() != actual.len()
        || actual.iter().any(|id| !expected.contains(id))
    {
        return Err(InventoryTransformationsError::BadRequest {
            error_code,
            message: "Execution lines must match every frozen recipe line exactly once".to_string(),
            details: None,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn execute_inventory_transformation(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    device_id: &str,
    meta: &LotCommandMeta<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    input: &ExecuteTransformationInput,
) -> Result<InventoryTransformationDetail, InventoryTransformationsError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();
    let transformation_id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;

    struct RecipeRow {
        id: String,
        site_id: Option<String>,
        name: String,
        kind: String,
        is_active: bool,
    }
    let recipe = tx
        .query_row(
            "SELECT id, site_id, name, kind, is_active
             FROM inventory_transformation_recipes
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, input.recipe_id],
            |r| {
                Ok(RecipeRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    name: r.get(2)?,
                    kind: r.get(3)?,
                    is_active: r.get::<_, i64>(4)? != 0,
                })
            },
        )
        .optional()?
        .ok_or_else(|| InventoryTransformationsError::NotFound {
            error_code: "TRANSFORMATION_RECIPE_NOT_FOUND",
            message: "Transformation recipe was not found".to_string(),
            details: None,
        })?;

    if !recipe.is_active {
        return Err(InventoryTransformationsError::Conflict {
            error_code: "TRANSFORMATION_RECIPE_INACTIVE",
            message: "Inactive transformation recipes cannot be executed".to_string(),
            details: None,
        });
    }
    if let Some(ref rsid) = recipe.site_id
        && rsid != &input.site_id
    {
        return Err(InventoryTransformationsError::BadRequest {
            error_code: "TRANSFORMATION_SITE_NOT_FOUND",
            message: "This transformation recipe is not available at the selected site".to_string(),
            details: None,
        });
    }

    let site_row: Option<(bool, String)> = tx
        .query_row(
            "SELECT is_active, name FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, input.site_id],
            |r| Ok((r.get::<_, i64>(0)? != 0, r.get(1)?)),
        )
        .optional()?;
    let Some((true, site_name)) = site_row else {
        return Err(InventoryTransformationsError::BadRequest {
            error_code: "TRANSFORMATION_SITE_NOT_FOUND",
            message: "Transformation site was not found or is inactive".to_string(),
            details: None,
        });
    };

    struct RecipeInRow {
        id: String,
        product_id: String,
    }
    let mut ri_stmt = tx.prepare(
        "SELECT id, product_id FROM inventory_transformation_recipe_inputs
         WHERE tenant_id = ?1 AND recipe_id = ?2 ORDER BY position ASC",
    )?;
    let recipe_inputs: Vec<RecipeInRow> = ri_stmt
        .query_map(params![tenant_id, recipe.id], |r| {
            Ok(RecipeInRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(ri_stmt);

    struct RecipeOutRow {
        id: String,
        product_id: String,
        allocation_weight: f64,
        role: String,
    }
    let mut ro_stmt = tx.prepare(
        "SELECT id, product_id, allocation_weight, role
         FROM inventory_transformation_recipe_outputs
         WHERE tenant_id = ?1 AND recipe_id = ?2 ORDER BY position ASC",
    )?;
    let recipe_outputs: Vec<RecipeOutRow> = ro_stmt
        .query_map(params![tenant_id, recipe.id], |r| {
            Ok(RecipeOutRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                allocation_weight: r.get(2)?,
                role: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(ro_stmt);

    let actual_in_ids: Vec<&str> = input
        .inputs
        .iter()
        .map(|l| l.recipe_input_id.as_str())
        .collect();
    let expected_in_ids: Vec<&str> = recipe_inputs.iter().map(|l| l.id.as_str()).collect();
    assert_exact_ids(
        &actual_in_ids,
        &expected_in_ids,
        "TRANSFORMATION_INPUT_MISMATCH",
    )?;

    let actual_out_ids: Vec<&str> = input
        .outputs
        .iter()
        .map(|l| l.recipe_output_id.as_str())
        .collect();
    let expected_out_ids: Vec<&str> = recipe_outputs.iter().map(|l| l.id.as_str()).collect();
    assert_exact_ids(
        &actual_out_ids,
        &expected_out_ids,
        "TRANSFORMATION_OUTPUT_MISMATCH",
    )?;

    let mut product_ids = Vec::new();
    let mut seen_pids = HashSet::new();
    for pid in recipe_inputs
        .iter()
        .map(|r| &r.product_id)
        .chain(recipe_outputs.iter().map(|r| &r.product_id))
    {
        if seen_pids.insert(pid.as_str()) {
            product_ids.push(pid.clone());
        }
    }
    assert_transformation_excludes_pharmacy_products(&tx, tenant_id, &product_ids)?;

    #[derive(Clone)]
    struct ProdMeta {
        id: String,
        cost: f64,
        initial_cost: f64,
        tracks_lots: bool,
        sync_version: Option<i64>,
    }
    struct ProdQueryRow {
        cost: f64,
        initial_cost: f64,
        is_active: bool,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
        sync_version: Option<i64>,
    }
    let mut product_by_id: HashMap<String, ProdMeta> = HashMap::new();
    for pid in &product_ids {
        let row = tx
            .query_row(
                "SELECT cost, initial_cost, is_active, tracks_stock, tracks_lots,
                        tracks_serials, catalog_type, sync_version
                 FROM products WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, pid],
                |r| {
                    Ok(ProdQueryRow {
                        cost: r.get(0)?,
                        initial_cost: r.get(1)?,
                        is_active: r.get::<_, i64>(2)? != 0,
                        tracks_stock: r.get::<_, i64>(3)? != 0,
                        tracks_lots: r.get::<_, i64>(4)? != 0,
                        tracks_serials: r.get::<_, i64>(5)? != 0,
                        catalog_type: r.get(6)?,
                        sync_version: r.get(7)?,
                    })
                },
            )
            .optional()?;
        let Some(ProdQueryRow {
            cost,
            initial_cost,
            is_active,
            tracks_stock,
            tracks_lots,
            tracks_serials,
            catalog_type,
            sync_version,
        }) = row
        else {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_PRODUCT_NOT_FOUND",
                message: "A recipe product is not active stock".to_string(),
                details: Some(json!({ "productId": pid })),
            });
        };
        if !is_active || !tracks_stock || catalog_type == "variant_parent" {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_PRODUCT_NOT_FOUND",
                message: "A recipe product is not active stock".to_string(),
                details: Some(json!({ "productId": pid })),
            });
        }
        if tracks_serials {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_SERIAL_UNSUPPORTED",
                message: "Serialized products cannot be transformed".to_string(),
                details: Some(json!({ "productId": pid })),
            });
        }
        round_transformation_money(cost)?;
        round_transformation_money(initial_cost)?;
        product_by_id.insert(
            pid.clone(),
            ProdMeta {
                id: pid.clone(),
                cost,
                initial_cost,
                tracks_lots,
                sync_version,
            },
        );
    }

    let input_by_recipe_id: HashMap<&str, &ExecInputLine> = input
        .inputs
        .iter()
        .map(|l| (l.recipe_input_id.as_str(), l))
        .collect();
    let output_by_recipe_id: HashMap<&str, &ExecOutputLine> = input
        .outputs
        .iter()
        .map(|l| (l.recipe_output_id.as_str(), l))
        .collect();
    let recipe_input_by_id: HashMap<&str, &RecipeInRow> =
        recipe_inputs.iter().map(|r| (r.id.as_str(), r)).collect();

    let mut stock_state: HashMap<String, f64> = HashMap::new();
    for pid in &product_ids {
        stock_state.insert(
            pid.clone(),
            get_product_stock_total_in_tx(&tx, tenant_id, pid)?,
        );
    }

    let trimmed_notes = input
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    tx.execute(
        "INSERT INTO inventory_transformations (
            id, tenant_id, site_id, recipe_id, recipe_name_snapshot, kind_snapshot,
            status, total_input_cost, total_output_cost, notes, executed_by,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'completed', 0, 0, ?7, ?8, 'pending', 1, ?9, ?9)",
        params![
            transformation_id,
            tenant_id,
            input.site_id,
            recipe.id,
            recipe.name,
            recipe.kind,
            trimmed_notes,
            actor_id,
            now,
        ],
    )?;

    let mut movement_ids: Vec<String> = Vec::new();
    let mut mutated_lot_ids: Vec<String> = Vec::new();
    let mut stored_input_by_key: HashMap<String, (String, f64)> = HashMap::new();
    let mut resulting_cost_by_pid: HashMap<String, (f64, f64)> = HashMap::new();

    let record_movement = |tx: &Transaction<'_>,
                           stock_state: &mut HashMap<String, f64>,
                           movement_ids: &mut Vec<String>,
                           product_id: &str,
                           quantity: f64,
                           notes: &str,
                           value_delta: Option<ValueDeltaCents>|
     -> Result<(i64, Option<i64>), InventoryTransformationsError> {
        let prev_stock = stock_state.get(product_id).copied().unwrap_or(0.0);
        let new_stock = round_quantity(prev_stock + quantity, 12);
        if !prev_stock.is_finite() || !new_stock.is_finite() {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "INVENTORY_QUANTITY_OUT_OF_RANGE",
                message: "Transformation movement totals must remain finite".to_string(),
                details: Some(json!({ "productId": product_id })),
            });
        }
        let site_on_hand = get_site_on_hand_in_tx(tx, tenant_id, &input.site_id, product_id)?;
        if quantity < 0.0 && site_on_hand + QUANTITY_EPSILON < quantity.abs() {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "TRANSFORMATION_INSUFFICIENT_STOCK",
                message: "Transformation input exceeds stock at the selected site".to_string(),
                details: Some(json!({
                    "productId": product_id,
                    "siteId": input.site_id,
                    "available": site_on_hand,
                    "requested": quantity.abs(),
                })),
            });
        }
        let effective_delta = if quantity < 0.0 {
            settle_debited_balance(site_on_hand, quantity.abs()) - site_on_hand
        } else {
            quantity
        };
        let applied = apply_inventory_balance_delta_full_in_tx(
            tx,
            tenant_id,
            &input.site_id,
            product_id,
            effective_delta,
            site_on_hand,
            value_delta,
            true,
            false,
            &now,
        )?;
        let balance_version: i64 = tx.query_row(
            "SELECT version FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
            params![tenant_id, input.site_id, product_id],
            |r| r.get(0),
        )?;
        let mov_id = nanoid_21();
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type, quantity,
                previous_stock, new_stock, inventory_value_delta_cents, cogs_value_delta_cents,
                reference, notes, created_by, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'transformation', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
            params![
                mov_id,
                tenant_id,
                product_id,
                input.site_id,
                quantity,
                prev_stock,
                new_stock,
                applied.inventory_value_delta_cents,
                applied.cogs_value_delta_cents,
                transformation_id,
                notes,
                actor_id,
                now,
            ],
        )?;
        stock_state.insert(product_id.to_string(), new_stock);
        movement_ids.push(mov_id);
        Ok((balance_version, applied.valuation_version))
    };

    let mut total_input_cost = 0.0_f64;
    for ri in &recipe_inputs {
        let actual = input_by_recipe_id[ri.id.as_str()];
        let prod = &product_by_id[&ri.product_id];
        if prod.tracks_lots {
            let allocs = actual.lot_allocations.as_deref().unwrap_or(&[]);
            let allocated_qty = allocs
                .iter()
                .fold(0.0, |sum, a| round_quantity(sum + a.base_quantity, 12));
            if allocs.is_empty() || !equal_quantity(allocated_qty, actual.base_quantity) {
                return Err(InventoryTransformationsError::BadRequest {
                    error_code: "TRANSFORMATION_LOT_REQUIRED",
                    message:
                        "Lot-tracked inputs require exact allocations matching the input quantity"
                            .to_string(),
                    details: Some(json!({
                        "recipeInputId": ri.id,
                        "allocated": allocated_qty,
                        "required": actual.base_quantity,
                    })),
                });
            }
            let exact_allocs: Vec<ExactLotAllocation> = allocs
                .iter()
                .map(|a| ExactLotAllocation {
                    lot_id: a.lot_id.clone(),
                    quantity: a.base_quantity,
                })
                .collect();
            let consumed = consume_exact_inventory_lots_in_tx(
                &tx,
                tenant_id,
                &input.site_id,
                &prod.id,
                &exact_allocs,
                &now,
                Some(&clock.business_date),
            )?;
            for lot in consumed {
                if matches!(
                    lot.source_status.as_str(),
                    "expired" | "quarantined" | "recalled"
                ) {
                    return Err(InventoryTransformationsError::Conflict {
                        error_code: "TRANSFORMATION_LOT_NOT_VENDABLE",
                        message: "Non-vendable lots cannot become transformed sellable output"
                            .to_string(),
                        details: Some(json!({ "lotId": lot.lot_id, "status": lot.source_status })),
                    });
                }
                round_transformation_money(lot.unit_cost)?;
                let line_total = round_transformation_money(lot.total_cost)?;
                total_input_cost = round_transformation_money(total_input_cost + line_total)?;
                let id = nanoid_21();
                tx.execute(
                    "INSERT INTO inventory_transformation_inputs (
                        id, tenant_id, transformation_id, recipe_input_id, product_id,
                        lot_id, lot_number_snapshot, expires_at_snapshot, source_status_snapshot,
                        base_quantity, unit_cost, total_cost, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        id,
                        tenant_id,
                        transformation_id,
                        ri.id,
                        prod.id,
                        lot.lot_id,
                        lot.lot_number,
                        lot.expires_at,
                        lot.source_status,
                        lot.quantity,
                        lot.unit_cost,
                        line_total,
                        now,
                    ],
                )?;
                stored_input_by_key.insert(format!("{}:{}", ri.id, lot.lot_id), (id, lot.quantity));
                mutated_lot_ids.push(lot.lot_id);
            }
        } else {
            if actual
                .lot_allocations
                .as_ref()
                .is_some_and(|a| !a.is_empty())
            {
                return Err(InventoryTransformationsError::BadRequest {
                    error_code: "TRANSFORMATION_LOT_NOT_ALLOWED",
                    message: "Non-lot inputs cannot include lot allocations".to_string(),
                    details: None,
                });
            }
            round_transformation_money(actual.base_quantity * prod.initial_cost)?;
            let valuation = read_product_valuation(&tx, tenant_id, &prod.id)?;
            let line_total = match valuation {
                Some(ref val) => {
                    let planned = plan_product_value_delta(val, -actual.base_quantity)?;
                    from_cents_f64(-planned.inventory_cents)?
                }
                None => round_transformation_money(actual.base_quantity * prod.initial_cost)?,
            };
            total_input_cost = round_transformation_money(total_input_cost + line_total)?;
            let id = nanoid_21();
            tx.execute(
                "INSERT INTO inventory_transformation_inputs (
                    id, tenant_id, transformation_id, recipe_input_id, product_id,
                    lot_id, lot_number_snapshot, expires_at_snapshot, source_status_snapshot,
                    base_quantity, unit_cost, total_cost, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, NULL, NULL, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    tenant_id,
                    transformation_id,
                    ri.id,
                    prod.id,
                    actual.base_quantity,
                    prod.initial_cost,
                    line_total,
                    now,
                ],
            )?;
            stored_input_by_key.insert(format!("{}:", ri.id), (id, actual.base_quantity));
        }

        record_movement(
            &tx,
            &mut stock_state,
            &mut movement_ids,
            &prod.id,
            -actual.base_quantity,
            &recipe.name,
            None,
        )?;
    }

    let mut waste_by_key: HashMap<String, f64> = HashMap::new();
    for waste in &input.waste {
        let Some(ri) = recipe_input_by_id.get(waste.recipe_input_id.as_str()) else {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_INPUT_MISMATCH",
                message: "Waste references an input outside this recipe".to_string(),
                details: None,
            });
        };
        let prod = &product_by_id[&ri.product_id];
        if prod.tracks_lots && waste.lot_id.is_none() {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_LOT_REQUIRED",
                message: "Waste from a lot-tracked input must identify its consumed lot"
                    .to_string(),
                details: None,
            });
        }
        if !prod.tracks_lots && waste.lot_id.is_some() {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_LOT_NOT_ALLOWED",
                message: "Waste from a non-lot input cannot identify a lot".to_string(),
                details: None,
            });
        }
        let key = format!(
            "{}:{}",
            waste.recipe_input_id,
            waste.lot_id.as_deref().unwrap_or("")
        );
        let Some((stored_id, stored_qty)) = stored_input_by_key.get(&key) else {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_INPUT_MISMATCH",
                message: "Waste must reference an exact consumed input".to_string(),
                details: None,
            });
        };
        let accum = round_quantity(
            waste_by_key.get(&key).copied().unwrap_or(0.0) + waste.base_quantity,
            12,
        );
        if accum - *stored_qty > QUANTITY_EPSILON {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_WASTE_EXCEEDS_INPUT",
                message: "Waste cannot exceed the exact consumed input quantity".to_string(),
                details: None,
            });
        }
        waste_by_key.insert(key, accum);
        tx.execute(
            "INSERT INTO inventory_transformation_waste
                (id, tenant_id, transformation_id, transformation_input_id, base_quantity, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                nanoid_21(),
                tenant_id,
                transformation_id,
                stored_id,
                waste.base_quantity,
                waste.reason.trim(),
                now,
            ],
        )?;
    }

    let weights: Vec<f64> = recipe_outputs
        .iter()
        .map(|ro| {
            let actual = output_by_recipe_id[ro.id.as_str()];
            actual.allocation_weight.unwrap_or(ro.allocation_weight)
        })
        .collect();
    let allocated_costs = allocate_money_by_weights(total_input_cost, &weights)?;

    for (pos, ro) in recipe_outputs.iter().enumerate() {
        let actual = output_by_recipe_id[ro.id.as_str()];
        let allocation_weight = weights[pos];
        let allocated_cost = allocated_costs[pos];
        let prod = &product_by_id[&ro.product_id];
        let unit_cost = round_transformation_money(allocated_cost / actual.base_quantity)?;
        let prev_cost = prod.cost;
        let prev_initial_cost = prod.initial_cost;
        let resulting_sync_version = prod.sync_version.unwrap_or(0) + 1;
        let prev_stock = stock_state.get(&prod.id).copied().unwrap_or(0.0);
        let prev_val = read_product_valuation(&tx, tenant_id, &prod.id)?;
        let alloc_cents = to_cents_i128(allocated_cost).ok_or_else(|| {
            InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_COST_OUT_OF_RANGE",
                message: "Allocated cost exceeds safe cent range".to_string(),
                details: None,
            }
        })?;

        let resulting_product_cost = if prev_stock > QUANTITY_EPSILON {
            let num = match prev_val {
                Some(ref pv) => from_cents_f64(pv.cogs_value_cents + alloc_cents)?,
                None => prev_stock * prev_cost + allocated_cost,
            };
            round_transformation_money(num / (prev_stock + actual.base_quantity))?
        } else {
            unit_cost
        };
        let resulting_product_initial_cost = if prev_stock > QUANTITY_EPSILON {
            let num = match prev_val {
                Some(ref pv) => from_cents_f64(pv.inventory_value_cents + alloc_cents)?,
                None => prev_stock * prev_initial_cost + allocated_cost,
            };
            round_transformation_money(num / (prev_stock + actual.base_quantity))?
        } else {
            unit_cost
        };

        let mut lot_id: Option<String> = None;
        let mut lot_number_snap: Option<String> = None;
        let mut expires_at_snap: Option<String> = None;
        if prod.tracks_lots {
            let Some(ref lot_spec) = actual.lot else {
                return Err(InventoryTransformationsError::BadRequest {
                    error_code: "TRANSFORMATION_LOT_REQUIRED",
                    message: "Lot-tracked outputs require a new lot identity".to_string(),
                    details: None,
                });
            };
            let existing_lot: Option<String> = tx
                .query_row(
                    "SELECT id FROM inventory_lots
                     WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 AND lot_number = ?4
                     LIMIT 1",
                    params![tenant_id, input.site_id, prod.id, lot_spec.lot_number],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(elid) = existing_lot {
                return Err(InventoryTransformationsError::Conflict {
                    error_code: "TRANSFORMATION_OUTPUT_LOT_EXISTS",
                    message: "Every transformed output batch requires a new lot number".to_string(),
                    details: Some(json!({ "lotId": elid, "lotNumber": lot_spec.lot_number })),
                });
            }
            let received = receive_inventory_lot_in_tx(
                &tx,
                &ReceiveInventoryLotParams {
                    tenant_id,
                    site_id: &input.site_id,
                    product_id: &prod.id,
                    lot_number: &lot_spec.lot_number,
                    expires_at: lot_spec.expires_at.as_deref(),
                    quantity: actual.base_quantity,
                    unit_cost,
                    total_cost: Some(allocated_cost),
                    notes: lot_spec.notes.as_deref().or(Some(recipe.name.as_str())),
                    incoming_status: None,
                    require_exact_expiry: false,
                    now: &now,
                    business_date: Some(&clock.business_date),
                },
            )?;
            if !received.created {
                return Err(InventoryTransformationsError::Conflict {
                    error_code: "TRANSFORMATION_OUTPUT_LOT_EXISTS",
                    message: "Every transformed output batch requires a new lot number".to_string(),
                    details: None,
                });
            }
            lot_id = Some(received.lot_id.clone());
            lot_number_snap = Some(lot_spec.lot_number.clone());
            expires_at_snap = lot_spec.expires_at.clone();
            mutated_lot_ids.push(received.lot_id);
        } else if actual.lot.is_some() {
            return Err(InventoryTransformationsError::BadRequest {
                error_code: "TRANSFORMATION_LOT_NOT_ALLOWED",
                message: "Non-lot outputs cannot include a lot identity".to_string(),
                details: None,
            });
        }

        if let Some(ref pv) = prev_val
            && pv.stored_inventory_cents.is_none()
        {
            apply_product_value_delta(
                &tx,
                pv,
                0.0,
                ValueDeltaCents {
                    inventory_cents: 0,
                    cogs_cents: 0,
                },
            )?;
        }

        let cost_changed = match prod.sync_version {
            Some(sv) => tx.execute(
                "UPDATE products
                 SET cost = ?1,
                     initial_cost = ?2,
                     version = version + CASE WHEN cost IS NOT ?1 OR initial_cost IS NOT ?2 THEN 1 ELSE 0 END,
                     sync_status = 'pending',
                     sync_version = ?3,
                     updated_at = ?4
                 WHERE tenant_id = ?5 AND id = ?6 AND cost = ?7 AND initial_cost = ?8 AND sync_version = ?9",
                params![
                    resulting_product_cost,
                    resulting_product_initial_cost,
                    resulting_sync_version,
                    now,
                    tenant_id,
                    prod.id,
                    prev_cost,
                    prev_initial_cost,
                    sv,
                ],
            )?,
            None => tx.execute(
                "UPDATE products
                 SET cost = ?1,
                     initial_cost = ?2,
                     version = version + CASE WHEN cost IS NOT ?1 OR initial_cost IS NOT ?2 THEN 1 ELSE 0 END,
                     sync_status = 'pending',
                     sync_version = ?3,
                     updated_at = ?4
                 WHERE tenant_id = ?5 AND id = ?6 AND cost = ?7 AND initial_cost = ?8 AND sync_version IS NULL",
                params![
                    resulting_product_cost,
                    resulting_product_initial_cost,
                    resulting_sync_version,
                    now,
                    tenant_id,
                    prod.id,
                    prev_cost,
                    prev_initial_cost,
                ],
            )?,
        };
        if cost_changed != 1 {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "TRANSFORMATION_COST_CHANGED",
                message: "Product cost changed while the transformation was being recorded"
                    .to_string(),
                details: Some(json!({ "productId": prod.id })),
            });
        }
        resulting_cost_by_pid.insert(
            prod.id.clone(),
            (resulting_product_cost, resulting_product_initial_cost),
        );

        let (balance_version, valuation_version) = record_movement(
            &tx,
            &mut stock_state,
            &mut movement_ids,
            &prod.id,
            actual.base_quantity,
            &recipe.name,
            Some(ValueDeltaCents {
                inventory_cents: alloc_cents,
                cogs_cents: alloc_cents,
            }),
        )?;

        tx.execute(
            "INSERT INTO inventory_transformation_outputs (
                id, tenant_id, transformation_id, recipe_output_id, product_id,
                lot_id, lot_number_snapshot, expires_at_snapshot, role,
                base_quantity, allocation_weight, allocated_cost, unit_cost,
                previous_product_cost, previous_product_initial_cost,
                resulting_product_cost, resulting_product_initial_cost,
                resulting_product_sync_version, resulting_balance_version,
                resulting_valuation_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
            params![
                nanoid_21(),
                tenant_id,
                transformation_id,
                ro.id,
                prod.id,
                lot_id,
                lot_number_snap,
                expires_at_snap,
                ro.role,
                actual.base_quantity,
                allocation_weight,
                allocated_cost,
                unit_cost,
                prev_cost,
                prev_initial_cost,
                resulting_product_cost,
                resulting_product_initial_cost,
                resulting_sync_version,
                balance_version,
                valuation_version,
                now,
            ],
        )?;
    }

    tx.execute(
        "UPDATE inventory_transformations
         SET total_input_cost = ?1, total_output_cost = ?1, updated_at = ?2
         WHERE tenant_id = ?3 AND id = ?4",
        params![total_input_cost, now, tenant_id, transformation_id],
    )?;

    let in_qty_total = input
        .inputs
        .iter()
        .fold(0.0, |s, l| round_quantity(s + l.base_quantity, 12));
    let out_qty_total = input
        .outputs
        .iter()
        .fold(0.0, |s, l| round_quantity(s + l.base_quantity, 12));
    let waste_qty_total = input
        .waste
        .iter()
        .fold(0.0, |s, l| round_quantity(s + l.base_quantity, 12));
    let after_val = json!({
        "status": "completed",
        "recipeId": recipe.id,
        "recipeName": recipe.name,
        "totalInputCost": total_input_cost,
        "totalOutputCost": total_input_cost,
    });
    let meta_val = json!({
        "siteId": input.site_id,
        "siteName": site_name,
        "kind": recipe.kind,
        "inputQuantity": in_qty_total,
        "outputQuantity": out_qty_total,
        "wasteQuantity": waste_qty_total,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "inventory.transformation.execute",
            resource_type: "inventory_transformation",
            resource_id: &transformation_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            created_at: None,
        },
    )?;

    let sync_agg = get_inventory_transformation_sync_aggregate(&tx, tenant_id, &transformation_id)?
        .ok_or_else(|| DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows))?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
            entity_type: "inventory_transformations",
            entity_id: &transformation_id,
            operation: "create",
            data: &sync_agg,
        },
    )?;
    for mov_id in &movement_ids {
        let mov_data = json!({ "id": mov_id, "transformationId": transformation_id });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                device_id: Some(device_id),
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.lookup.idempotency_key),
                entity_type: "inventory_movements",
                entity_id: mov_id,
                operation: "create",
                data: &mov_data,
            },
        )?;
    }
    for ro in &recipe_outputs {
        if let Some(&(cost, initial_cost)) = resulting_cost_by_pid.get(&ro.product_id) {
            let p_data = json!({
                "id": ro.product_id,
                "cost": cost,
                "initialCost": initial_cost,
                "transformationId": transformation_id,
            });
            enqueue_sync_in_tx(
                &tx,
                &EnqueueSyncArgs {
                    tenant_id,
                    device_id: Some(device_id),
                    operation_id: Some(meta.operation_id),
                    idempotency_key: Some(meta.lookup.idempotency_key),
                    entity_type: "products",
                    entity_id: &ro.product_id,
                    operation: "update",
                    data: &p_data,
                },
            )?;
        }
    }
    let mut ev = Map::new();
    ev.insert("transformationId".into(), json!(transformation_id));
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        tenant_id,
        device_id,
        meta.operation_id,
        meta.lookup.idempotency_key,
        &mutated_lot_ids,
        &ev,
    )?;

    let result = get_inventory_transformation(&tx, tenant_id, &transformation_id)?
        .ok_or_else(|| DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows))?;
    let result_json = serde_json::to_value(&result).unwrap_or(Value::Null);
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_json,
    )?;
    tx.commit()?;
    Ok(result)
}

// ============================================================================
// Void transformation
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn void_inventory_transformation(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    device_id: &str,
    meta: &LotCommandMeta<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    id: &str,
    reason: &str,
) -> Result<InventoryTransformationDetail, InventoryTransformationsError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();
    let trimmed_reason = reason.trim().to_string();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;

    struct HeaderRow {
        id: String,
        site_id: String,
        recipe_id: Option<String>,
        recipe_name_snapshot: String,
        status: String,
        sync_version: Option<i64>,
        created_at: String,
    }
    let header = tx
        .query_row(
            "SELECT id, site_id, recipe_id, recipe_name_snapshot, status, sync_version, created_at
             FROM inventory_transformations
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| {
                Ok(HeaderRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    recipe_id: r.get(2)?,
                    recipe_name_snapshot: r.get(3)?,
                    status: r.get(4)?,
                    sync_version: r.get(5)?,
                    created_at: r.get(6)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| InventoryTransformationsError::NotFound {
            error_code: "TRANSFORMATION_NOT_FOUND",
            message: "Inventory transformation was not found".to_string(),
            details: None,
        })?;

    if header.status != "completed" {
        return Err(InventoryTransformationsError::Conflict {
            error_code: "TRANSFORMATION_NOT_COMPLETED",
            message: "Only a completed inventory transformation can be voided".to_string(),
            details: Some(json!({ "status": header.status })),
        });
    }

    struct InRow {
        id: String,
        product_id: String,
        lot_id: Option<String>,
        lot_number_snapshot: Option<String>,
        expires_at_snapshot: Option<String>,
        base_quantity: f64,
        unit_cost: f64,
        total_cost: f64,
    }
    let mut in_stmt = tx.prepare(
        "SELECT id, product_id, lot_id, lot_number_snapshot, expires_at_snapshot,
                base_quantity, unit_cost, total_cost
         FROM inventory_transformation_inputs
         WHERE tenant_id = ?1 AND transformation_id = ?2",
    )?;
    let inputs: Vec<InRow> = in_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(InRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                lot_id: r.get(2)?,
                lot_number_snapshot: r.get(3)?,
                expires_at_snapshot: r.get(4)?,
                base_quantity: r.get(5)?,
                unit_cost: r.get(6)?,
                total_cost: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(in_stmt);

    struct OutRow {
        product_id: String,
        lot_id: Option<String>,
        lot_number_snapshot: Option<String>,
        expires_at_snapshot: Option<String>,
        base_quantity: f64,
        allocated_cost: f64,
        unit_cost: f64,
        previous_product_cost: f64,
        previous_product_initial_cost: f64,
        resulting_product_cost: f64,
        resulting_product_initial_cost: f64,
        resulting_product_sync_version: i64,
        resulting_balance_version: i64,
        resulting_valuation_version: Option<i64>,
    }
    let mut out_stmt = tx.prepare(
        "SELECT product_id, lot_id, lot_number_snapshot, expires_at_snapshot,
                base_quantity, allocated_cost, unit_cost,
                previous_product_cost, previous_product_initial_cost,
                resulting_product_cost, resulting_product_initial_cost,
                resulting_product_sync_version, resulting_balance_version,
                resulting_valuation_version
         FROM inventory_transformation_outputs
         WHERE tenant_id = ?1 AND transformation_id = ?2",
    )?;
    let outputs: Vec<OutRow> = out_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(OutRow {
                product_id: r.get(0)?,
                lot_id: r.get(1)?,
                lot_number_snapshot: r.get(2)?,
                expires_at_snapshot: r.get(3)?,
                base_quantity: r.get(4)?,
                allocated_cost: r.get(5)?,
                unit_cost: r.get(6)?,
                previous_product_cost: r.get(7)?,
                previous_product_initial_cost: r.get(8)?,
                resulting_product_cost: r.get(9)?,
                resulting_product_initial_cost: r.get(10)?,
                resulting_product_sync_version: r.get(11)?,
                resulting_balance_version: r.get(12)?,
                resulting_valuation_version: r.get(13)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(out_stmt);

    if inputs.is_empty() || outputs.is_empty() {
        return Err(InventoryTransformationsError::Conflict {
            error_code: "TRANSFORMATION_NOT_COMPLETED",
            message: "Transformation provenance is incomplete and cannot be reversed".to_string(),
            details: None,
        });
    }

    // Verify input lots unchanged.
    for inp in &inputs {
        let Some(ref lid) = inp.lot_id else {
            continue;
        };
        let lot: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT product_id, lot_number, expires_at FROM inventory_lots
                 WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3 LIMIT 1",
                params![tenant_id, header.site_id, lid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let valid = lot.is_some_and(|(pid, lnum, exp)| {
            pid == inp.product_id
                && Some(lnum) == inp.lot_number_snapshot
                && exp == inp.expires_at_snapshot
        });
        if !valid {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "TRANSFORMATION_INPUT_CHANGED",
                message: "An exact input lot identity changed after the transformation".to_string(),
                details: Some(json!({ "transformationInputId": inp.id, "lotId": lid })),
            });
        }
    }

    // Verify every output product, site balance, and output lot untouched.
    let frozen_bdate = DateTime::parse_from_rfc3339(&header.created_at)
        .ok()
        .and_then(|dt| calendar_day_in_timezone(dt.with_timezone(&Utc), &clock.timezone));

    for out in &outputs {
        let prod: Option<(f64, f64, Option<i64>, i64)> = tx
            .query_row(
                "SELECT cost, initial_cost, sync_version, valuation_version
                 FROM products WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, out.product_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let cost_ok = prod.is_some_and(|(cur_cost, cur_init, cur_sv, cur_vv)| {
            let cc = try_round_money_to_safe_cents(cur_cost);
            let ci = try_round_money_to_safe_cents(cur_init);
            let rc = try_round_money_to_safe_cents(out.resulting_product_cost);
            let ri = try_round_money_to_safe_cents(out.resulting_product_initial_cost);
            let pc = try_round_money_to_safe_cents(out.previous_product_cost);
            let pi = try_round_money_to_safe_cents(out.previous_product_initial_cost);
            matches!((cc, ci, rc, ri, pc, pi), (Some(cc), Some(ci), Some(rc), Some(ri), Some(pc), Some(pi))
                if cc >= 0.0 && ci >= 0.0 && rc >= 0.0 && ri >= 0.0 && pc >= 0.0 && pi >= 0.0
                && cc == rc && ci == ri
                && cur_sv == Some(out.resulting_product_sync_version)
                && out.resulting_valuation_version.is_none_or(|rv| cur_vv == rv))
        });
        if !cost_ok {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "TRANSFORMATION_COST_CHANGED",
                message: "A resulting product cost changed after the transformation".to_string(),
                details: Some(json!({ "productId": out.product_id })),
            });
        }

        let balance: Option<(f64, i64)> = tx
            .query_row(
                "SELECT on_hand, version FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![tenant_id, header.site_id, out.product_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let bal_ok = balance.is_some_and(|(oh, ver)| {
            oh.is_finite()
                && ver == out.resulting_balance_version
                && oh + QUANTITY_EPSILON >= out.base_quantity
        });
        if !bal_ok {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "TRANSFORMATION_OUTPUT_CONSUMED",
                message: "Resulting stock changed after the transformation".to_string(),
                details: Some(json!({
                    "productId": out.product_id,
                    "expectedBalanceVersion": out.resulting_balance_version,
                    "currentBalanceVersion": balance.map(|b| b.1),
                })),
            });
        }

        if let Some(ref lid) = out.lot_id {
            let lot: Option<(String, Option<String>, String, f64, f64)> = tx
                .query_row(
                    "SELECT lot_number, expires_at, status, on_hand, unit_cost
                     FROM inventory_lots
                     WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 AND id = ?4
                     LIMIT 1",
                    params![tenant_id, header.site_id, out.product_id, lid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let frozen_status = if is_lot_expired_at(
                out.expires_at_snapshot.as_deref(),
                &header.created_at,
                frozen_bdate.as_deref(),
            ) {
                "expired"
            } else {
                "active"
            };
            let lot_ok = lot.is_some_and(|(lnum, exp, status, oh, uc)| {
                let current_status =
                    if matches!(status.as_str(), "quarantined" | "expired" | "recalled") {
                        status.as_str()
                    } else if is_lot_expired_at(exp.as_deref(), &now, Some(&clock.business_date)) {
                        "expired"
                    } else {
                        status.as_str()
                    };
                Some(lnum) == out.lot_number_snapshot
                    && exp == out.expires_at_snapshot
                    && current_status == frozen_status
                    && equal_quantity(oh, out.base_quantity)
                    && equal_quantity(uc, out.unit_cost)
            });
            if !lot_ok {
                return Err(InventoryTransformationsError::Conflict {
                    error_code: "TRANSFORMATION_OUTPUT_CONSUMED",
                    message: "The exact output lot changed after the transformation".to_string(),
                    details: Some(json!({ "productId": out.product_id, "lotId": lid })),
                });
            }
        }
    }

    struct OrigMov {
        product_id: String,
        quantity: f64,
        inv_cents: Option<i64>,
        cogs_cents: Option<i64>,
    }
    let mut om_stmt = tx.prepare(
        "SELECT product_id, quantity, inventory_value_delta_cents, cogs_value_delta_cents
         FROM inventory_movements
         WHERE tenant_id = ?1 AND site_id = ?2 AND reference = ?3 AND type = 'transformation'",
    )?;
    let original_movements: Vec<OrigMov> = om_stmt
        .query_map(params![tenant_id, header.site_id, header.id], |r| {
            Ok(OrigMov {
                product_id: r.get(0)?,
                quantity: r.get(1)?,
                inv_cents: r.get(2)?,
                cogs_cents: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(om_stmt);

    let mut movement_ids: Vec<String> = Vec::new();
    let mut mutated_lot_ids: Vec<String> = Vec::new();
    let mut restored_costs: Vec<(String, f64, f64)> = Vec::new();

    let record_reversal_movement = |tx: &Transaction<'_>,
                                    movement_ids: &mut Vec<String>,
                                    product_id: &str,
                                    quantity: f64,
                                    notes: &str,
                                    value_delta: Option<ValueDeltaCents>|
     -> Result<(), InventoryTransformationsError> {
        let prev_stock = get_product_stock_total_in_tx(tx, tenant_id, product_id)?;
        let new_stock = round_quantity(prev_stock + quantity, 12);
        if !prev_stock.is_finite() || !new_stock.is_finite() {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "INVENTORY_QUANTITY_OUT_OF_RANGE",
                message: "Transformation reversal movement totals must remain finite".to_string(),
                details: Some(json!({ "productId": product_id })),
            });
        }
        let bal: Option<f64> = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![tenant_id, header.site_id, product_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(site_oh) = bal else {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "TRANSFORMATION_OUTPUT_CONSUMED",
                message: "Transformation stock is no longer available for reversal".to_string(),
                details: Some(json!({ "productId": product_id })),
            });
        };
        if quantity < 0.0 && site_oh + QUANTITY_EPSILON < quantity.abs() {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "TRANSFORMATION_OUTPUT_CONSUMED",
                message: "Transformation stock is no longer available for reversal".to_string(),
                details: Some(json!({ "productId": product_id })),
            });
        }
        let effective_delta = if quantity < 0.0 {
            settle_debited_balance(site_oh, quantity.abs()) - site_oh
        } else {
            quantity
        };
        let applied = apply_inventory_balance_delta_full_in_tx(
            tx,
            tenant_id,
            &header.site_id,
            product_id,
            effective_delta,
            site_oh,
            value_delta,
            true,
            false,
            &now,
        )?;
        let mov_id = nanoid_21();
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type, quantity,
                previous_stock, new_stock, inventory_value_delta_cents, cogs_value_delta_cents,
                reference, notes, created_by, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'transformation', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
            params![
                mov_id,
                tenant_id,
                product_id,
                header.site_id,
                quantity,
                prev_stock,
                new_stock,
                applied.inventory_value_delta_cents,
                applied.cogs_value_delta_cents,
                id,
                notes,
                actor_id,
                now,
            ],
        )?;
        movement_ids.push(mov_id);
        Ok(())
    };

    for out in &outputs {
        if let Some(ref lid) = out.lot_id {
            consume_exact_inventory_lots_in_tx(
                &tx,
                tenant_id,
                &header.site_id,
                &out.product_id,
                &[ExactLotAllocation {
                    lot_id: lid.clone(),
                    quantity: out.base_quantity,
                }],
                &now,
                Some(&clock.business_date),
            )?;
            mutated_lot_ids.push(lid.clone());
        }
        let rev_val = if out.resulting_valuation_version.is_some() {
            let ac = to_cents_i128(out.allocated_cost).ok_or_else(|| {
                InventoryTransformationsError::BadRequest {
                    error_code: "TRANSFORMATION_COST_OUT_OF_RANGE",
                    message: "Allocated cost exceeds safe cent range".to_string(),
                    details: None,
                }
            })?;
            Some(ValueDeltaCents {
                inventory_cents: -ac,
                cogs_cents: -ac,
            })
        } else {
            None
        };
        record_reversal_movement(
            &tx,
            &mut movement_ids,
            &out.product_id,
            -out.base_quantity,
            &header.recipe_name_snapshot,
            rev_val,
        )?;

        let changed = tx.execute(
            "UPDATE products
             SET cost = ?1,
                 initial_cost = ?2,
                 version = version + CASE WHEN cost IS NOT ?1 OR initial_cost IS NOT ?2 THEN 1 ELSE 0 END,
                 sync_status = 'pending',
                 sync_version = ?3,
                 updated_at = ?4
             WHERE tenant_id = ?5 AND id = ?6
               AND cost = ?7 AND initial_cost = ?8 AND sync_version = ?9",
            params![
                out.previous_product_cost,
                out.previous_product_initial_cost,
                out.resulting_product_sync_version + 1,
                now,
                tenant_id,
                out.product_id,
                out.resulting_product_cost,
                out.resulting_product_initial_cost,
                out.resulting_product_sync_version,
            ],
        )?;
        if changed != 1 {
            return Err(InventoryTransformationsError::Conflict {
                error_code: "TRANSFORMATION_COST_CHANGED",
                message: "Resulting product cost changed during reversal".to_string(),
                details: Some(json!({ "productId": out.product_id })),
            });
        }
        restored_costs.push((
            out.product_id.clone(),
            out.previous_product_cost,
            out.previous_product_initial_cost,
        ));
    }

    for inp in &inputs {
        if let Some(ref lid) = inp.lot_id {
            restore_exact_inventory_lot_in_tx(
                &tx,
                tenant_id,
                &header.site_id,
                &inp.product_id,
                lid,
                inp.base_quantity,
                Some(inp.unit_cost),
                Some(inp.total_cost),
                None,
                &now,
                Some(&clock.business_date),
            )?;
            mutated_lot_ids.push(lid.clone());
        }
        let orig = original_movements
            .iter()
            .find(|m| m.product_id == inp.product_id && m.quantity < 0.0);
        let orig_val = orig.and_then(|m| match (m.inv_cents, m.cogs_cents) {
            (Some(ic), Some(cc)) => Some(ValueDeltaCents {
                inventory_cents: -i128::from(ic),
                cogs_cents: -i128::from(cc),
            }),
            _ => None,
        });
        record_reversal_movement(
            &tx,
            &mut movement_ids,
            &inp.product_id,
            inp.base_quantity,
            &header.recipe_name_snapshot,
            orig_val,
        )?;
    }

    let next_sv = header.sync_version.unwrap_or(0) + 1;
    let status_changed = match header.sync_version {
        Some(sv) => tx.execute(
            "UPDATE inventory_transformations
             SET status = 'voided', voided_by = ?1, voided_at = ?2, void_reason = ?3,
                 sync_status = 'pending', sync_version = ?4, updated_at = ?2
             WHERE tenant_id = ?5 AND id = ?6 AND status = 'completed' AND sync_version = ?7",
            params![actor_id, now, trimmed_reason, next_sv, tenant_id, id, sv],
        )?,
        None => tx.execute(
            "UPDATE inventory_transformations
             SET status = 'voided', voided_by = ?1, voided_at = ?2, void_reason = ?3,
                 sync_status = 'pending', sync_version = ?4, updated_at = ?2
             WHERE tenant_id = ?5 AND id = ?6 AND status = 'completed' AND sync_version IS NULL",
            params![actor_id, now, trimmed_reason, next_sv, tenant_id, id],
        )?,
    };
    if status_changed != 1 {
        return Err(InventoryTransformationsError::Conflict {
            error_code: "TRANSFORMATION_NOT_COMPLETED",
            message: "Transformation state changed during reversal".to_string(),
            details: None,
        });
    }

    let before_val = json!({ "status": "completed" });
    let after_val = json!({ "status": "voided", "voidedAt": now });
    let meta_val = json!({
        "siteId": header.site_id,
        "recipeId": header.recipe_id,
        "recipeName": header.recipe_name_snapshot,
        "reason": trimmed_reason,
        "inputCount": inputs.len(),
        "outputCount": outputs.len(),
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "inventory.transformation.void",
            resource_type: "inventory_transformation",
            resource_id: id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            created_at: None,
        },
    )?;

    let sync_agg = get_inventory_transformation_sync_aggregate(&tx, tenant_id, id)?
        .ok_or_else(|| DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows))?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            device_id: Some(device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
            entity_type: "inventory_transformations",
            entity_id: id,
            operation: "update",
            data: &sync_agg,
        },
    )?;
    for mov_id in &movement_ids {
        let mov_data = json!({ "id": mov_id, "transformationId": id, "reversal": true });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                device_id: Some(device_id),
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.lookup.idempotency_key),
                entity_type: "inventory_movements",
                entity_id: mov_id,
                operation: "create",
                data: &mov_data,
            },
        )?;
    }
    for (pid, cost, initial_cost) in &restored_costs {
        let p_data = json!({
            "id": pid,
            "cost": cost,
            "initialCost": initial_cost,
            "transformationId": id,
            "reversal": true,
        });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                device_id: Some(device_id),
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.lookup.idempotency_key),
                entity_type: "products",
                entity_id: pid,
                operation: "update",
                data: &p_data,
            },
        )?;
    }
    let mut ev = Map::new();
    ev.insert("transformationId".into(), json!(id));
    ev.insert("reversal".into(), json!(true));
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        tenant_id,
        device_id,
        meta.operation_id,
        meta.lookup.idempotency_key,
        &mutated_lot_ids,
        &ev,
    )?;

    let result = get_inventory_transformation(&tx, tenant_id, id)?
        .ok_or_else(|| DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows))?;
    let result_json = serde_json::to_value(&result).unwrap_or(Value::Null);
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_json,
    )?;
    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_cents_largest_remainder_exact_sum() {
        let res = allocate_cents_by_weights(100, &[1.0, 1.0, 1.0]).unwrap();
        assert_eq!(res, vec![34, 33, 33]);
        let res2 = allocate_cents_by_weights(1000, &[1.0, 3.0]).unwrap();
        assert_eq!(res2, vec![250, 750]);
        assert_eq!(allocate_cents_by_weights(i64::MIN, &[1.0]), None);
    }
}
