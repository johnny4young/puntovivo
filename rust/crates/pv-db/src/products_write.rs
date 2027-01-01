//! Product catalog mutations (`products.create`, `products.update`, `products.delete`)
//! mirroring `packages/server/src/application/products/{createProduct,updateProduct}.ts`
//! and `trpc/routers/products/mutations.ts`.
//!
//! Vertical/complex cases (lot/serial tracking, pharmacy profiles, bundles,
//! variant parents, modifier BOMs, multi-unit/provider assignments, custom
//! multi-tax arrays, returnable containers, and stock/cost-rebase updates)
//! fail closed to `FallbackToFastify` so Fastify handles them with full parity.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::is_url_scheme_blocked;
use crate::money::round_money;
use crate::products::{ProductDetail, get_product_by_id};
use crate::sales_create::resolve_tenant_currency_code;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx, validated_payload};
use crate::{DbError, nanoid_21, now_iso_utc};

const FRACTION_EPSILON: f64 = 1e-9;
const STOCK_EPSILON: f64 = 1e-9;

/// Validates 8-, 12-, and 13-digit GS1 check digits matching
/// `packages/shared/src/gs1.ts`. Non-numeric or other-length codes pass through.
pub fn has_invalid_gs1_check_digit(barcode: Option<&str>) -> bool {
    let code = barcode.map(str::trim).unwrap_or("");
    let len = code.len();
    if !(len == 8 || len == 12 || len == 13) || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let bytes = code.as_bytes();
    let mut sum: u32 = 0;
    let mut weight: u32 = 3;
    for i in (0..len - 1).rev() {
        sum += u32::from(bytes[i] - b'0') * weight;
        weight = 4 - weight;
    }
    let expected = (10 - (sum % 10)) % 10;
    expected != u32::from(bytes[len - 1] - b'0')
}

pub fn normalize_barcode(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedProductPricing {
    pub cost: f64,
    pub price: f64,
    pub price2: f64,
    pub price3: f64,
    pub margin_percent1: f64,
    pub margin_percent2: f64,
    pub margin_percent3: f64,
    pub margin_amount1: f64,
    pub margin_amount2: f64,
    pub margin_amount3: f64,
}

fn calculate_tier_pricing(
    cost_raw: f64,
    price: Option<f64>,
    margin_percent: Option<f64>,
    margin_amount: Option<f64>,
) -> (f64, f64, f64) {
    let cost = round_money(cost_raw.max(0.0));
    if let Some(p_raw) = price {
        let p = round_money(p_raw.max(0.0));
        let m_amt = round_money((p - cost).max(0.0));
        let m_pct = if cost == 0.0 {
            0.0
        } else {
            round_money((m_amt / cost) * 100.0)
        };
        return (p, m_pct, m_amt);
    }
    if let Some(mp_raw) = margin_percent {
        let m_pct = round_money(mp_raw.max(0.0));
        let m_amt = round_money((cost * m_pct) / 100.0);
        let p = round_money(cost + m_amt);
        return (p, m_pct, m_amt);
    }
    if let Some(ma_raw) = margin_amount {
        let m_amt = round_money(ma_raw.max(0.0));
        let p = round_money(cost + m_amt);
        let m_pct = if cost == 0.0 {
            0.0
        } else {
            round_money((m_amt / cost) * 100.0)
        };
        return (p, m_pct, m_amt);
    }
    (cost, 0.0, 0.0)
}

#[allow(clippy::too_many_arguments)]
pub fn normalize_product_pricing(
    cost: f64,
    price: f64,
    price2: f64,
    price3: f64,
    margin_percent1: Option<f64>,
    margin_percent2: Option<f64>,
    margin_percent3: Option<f64>,
    margin_amount1: Option<f64>,
    margin_amount2: Option<f64>,
    margin_amount3: Option<f64>,
) -> NormalizedProductPricing {
    let (p1, mp1, ma1) = calculate_tier_pricing(cost, Some(price), margin_percent1, margin_amount1);
    let (p2, mp2, ma2) =
        calculate_tier_pricing(cost, Some(price2), margin_percent2, margin_amount2);
    let (p3, mp3, ma3) =
        calculate_tier_pricing(cost, Some(price3), margin_percent3, margin_amount3);
    NormalizedProductPricing {
        cost: round_money(cost.max(0.0)),
        price: p1,
        price2: p2,
        price3: p3,
        margin_percent1: mp1,
        margin_percent2: mp2,
        margin_percent3: mp3,
        margin_amount1: ma1,
        margin_amount2: ma2,
        margin_amount3: ma3,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FractionPolicy {
    pub sell_by_fraction: bool,
    pub fraction_step: Option<f64>,
    pub fraction_minimum: Option<f64>,
}

fn is_positive_finite(v: Option<f64>) -> bool {
    v.is_some_and(|x| x.is_finite() && x > 0.0)
}

fn is_step_aligned(quantity: f64, step: f64) -> bool {
    let ratio = quantity / step;
    (ratio - ratio.round()).abs() < FRACTION_EPSILON
}

pub fn resolve_fraction_policy(
    sell_by_fraction: Option<bool>,
    fraction_step: Option<Option<f64>>,
    fraction_minimum: Option<Option<f64>>,
    existing: FractionPolicy,
) -> Result<FractionPolicy, ProductWriteError> {
    let sbf = sell_by_fraction.unwrap_or(existing.sell_by_fraction);
    let step = fraction_step.unwrap_or(existing.fraction_step);
    let min = fraction_minimum.unwrap_or(existing.fraction_minimum);

    if !sbf {
        return Ok(FractionPolicy {
            sell_by_fraction: false,
            fraction_step: None,
            fraction_minimum: None,
        });
    }
    if !is_positive_finite(step) {
        return Err(ProductWriteError::FractionStepRequired);
    }
    if !is_positive_finite(min) {
        return Err(ProductWriteError::FractionMinimumRequired);
    }
    let step_v = step.expect("checked positive");
    let min_v = min.expect("checked positive");
    if min_v < step_v {
        return Err(ProductWriteError::FractionMinimumBelowStep {
            fraction_step: step_v,
            fraction_minimum: min_v,
        });
    }
    if !is_step_aligned(min_v, step_v) {
        return Err(ProductWriteError::FractionMinimumNotAligned {
            fraction_step: step_v,
            fraction_minimum: min_v,
        });
    }
    Ok(FractionPolicy {
        sell_by_fraction: true,
        fraction_step: Some(step_v),
        fraction_minimum: Some(min_v),
    })
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProductInput {
    pub name: String,
    pub sku: String,
    pub description: Option<String>,
    pub category_id: Option<String>,
    pub price: f64,
    #[serde(default)]
    pub price2: f64,
    #[serde(default)]
    pub price3: f64,
    #[serde(default)]
    pub cost: f64,
    #[serde(default)]
    pub margin_percent1: f64,
    #[serde(default)]
    pub margin_percent2: f64,
    #[serde(default)]
    pub margin_percent3: f64,
    #[serde(default)]
    pub margin_amount1: f64,
    #[serde(default)]
    pub margin_amount2: f64,
    #[serde(default)]
    pub margin_amount3: f64,
    #[serde(default)]
    pub tax_rate: f64,
    pub vat_rate_id: Option<String>,
    pub tax_components: Option<Value>,
    pub provider_id: Option<String>,
    pub provider_assignments: Option<Value>,
    pub location_id: Option<String>,
    #[serde(default)]
    pub initial_cost: f64,
    #[serde(default)]
    pub stock: f64,
    #[serde(default)]
    pub min_stock: f64,
    #[serde(default)]
    pub sell_by_fraction: bool,
    pub fraction_step: Option<f64>,
    pub fraction_minimum: Option<f64>,
    #[serde(default = "default_true")]
    pub tracks_stock: bool,
    #[serde(default)]
    pub tracks_lots: bool,
    #[serde(default)]
    pub tracks_serials: bool,
    #[serde(default)]
    pub is_returnable_container: bool,
    #[serde(default)]
    pub returnable_deposit_amount: f64,
    #[serde(default = "default_true")]
    pub is_active: bool,
    pub barcode: Option<String>,
    pub image_url: Option<String>,
    pub unit_assignments: Option<Value>,
    pub pharmacy: Option<Value>,
    pub site_id: Option<String>,
}

/// Fast-path gate for `products.create`. Vertical/complex creations delegate
/// cleanly to Fastify with zero side effects.
pub fn is_create_product_fast_path(input: &CreateProductInput) -> bool {
    !(input
        .image_url
        .as_deref()
        .is_some_and(is_url_scheme_blocked)
        || input.tracks_lots
        || input.tracks_serials
        || input.is_returnable_container
        || input.pharmacy.as_ref().is_some_and(|v| !v.is_null())
        || input.tax_components.as_ref().is_some_and(|v| !v.is_null())
        || input.provider_id.is_some()
        || input
            .provider_assignments
            .as_ref()
            .is_some_and(|v| !v.is_null())
        || input
            .unit_assignments
            .as_ref()
            .is_some_and(|v| !v.is_null()))
}

fn deserialize_tri_str<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn deserialize_tri_f64<'de, D>(deserializer: D) -> Result<Option<Option<f64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProductInput {
    pub id: String,
    pub version: i64,
    pub name: Option<String>,
    pub sku: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub category_id: Option<Option<String>>,
    pub price: Option<f64>,
    pub price2: Option<f64>,
    pub price3: Option<f64>,
    pub cost: Option<f64>,
    pub margin_percent1: Option<f64>,
    pub margin_percent2: Option<f64>,
    pub margin_percent3: Option<f64>,
    pub margin_amount1: Option<f64>,
    pub margin_amount2: Option<f64>,
    pub margin_amount3: Option<f64>,
    pub tax_rate: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub vat_rate_id: Option<Option<String>>,
    pub tax_components: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub provider_id: Option<Option<String>>,
    pub provider_assignments: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub location_id: Option<Option<String>>,
    pub initial_cost: Option<f64>,
    pub stock: Option<f64>,
    pub min_stock: Option<f64>,
    pub sell_by_fraction: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_tri_f64")]
    pub fraction_step: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_tri_f64")]
    pub fraction_minimum: Option<Option<f64>>,
    pub tracks_stock: Option<bool>,
    pub tracks_lots: Option<bool>,
    pub tracks_serials: Option<bool>,
    pub is_returnable_container: Option<bool>,
    pub returnable_deposit_amount: Option<f64>,
    pub is_active: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub barcode: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub image_url: Option<Option<String>>,
    pub unit_assignments: Option<Value>,
    pub pharmacy: Option<Value>,
}

/// Input-level gate for `products.update`. Edits touching stock, cost/valuation
/// rebase, tracking flags, pharmacy, units, providers, multi-tax, or returnables
/// fall back cleanly to Fastify.
pub fn is_update_product_fast_path_input(input: &UpdateProductInput) -> bool {
    input.stock.is_none()
        && input.cost.is_none()
        && input.initial_cost.is_none()
        && input.tracks_stock.is_none()
        && input.tracks_lots.is_none()
        && input.tracks_serials.is_none()
        && input.is_returnable_container.is_none()
        && input.returnable_deposit_amount.is_none()
        && input.pharmacy.is_none()
        && input.unit_assignments.is_none()
        && input.provider_id.is_none()
        && input.provider_assignments.is_none()
        && input.tax_components.is_none()
        && !input
            .image_url
            .as_ref()
            .and_then(|url| url.as_deref())
            .is_some_and(is_url_scheme_blocked)
        && [
            input.margin_percent1,
            input.margin_percent2,
            input.margin_percent3,
            input.margin_amount1,
            input.margin_amount2,
            input.margin_amount3,
        ]
        .iter()
        .flatten()
        .all(|margin| *margin >= 0.0)
}

#[derive(Debug)]
pub enum ProductWriteError {
    FallbackToFastify,
    NotFound,
    StaleVersion {
        expected: i64,
    },
    SkuConflict,
    BarcodeCheckDigitInvalid,
    BarcodeConflict {
        barcode: String,
    },
    ServiceRequiresZeroStock,
    VatRateNotFound,
    CategoryNotFound,
    LocationNotFound,
    SiteNotFound,
    SiteInactive,
    OpeningStockSiteRequired,
    FractionStepRequired,
    FractionMinimumRequired,
    FractionMinimumBelowStep {
        fraction_step: f64,
        fraction_minimum: f64,
    },
    FractionMinimumNotAligned {
        fraction_step: f64,
        fraction_minimum: f64,
    },
    InventoryValueChanged,
    Db(DbError),
}

impl From<DbError> for ProductWriteError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for ProductWriteError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

pub(crate) fn assert_unique_product_barcode_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    exclude_product_id: Option<&str>,
    barcode: Option<&str>,
) -> Result<(), ProductWriteError> {
    let Some(code) = normalize_barcode(barcode) else {
        return Ok(());
    };
    let prod_conflict: Option<String> = if let Some(excl) = exclude_product_id {
        tx.query_row(
            "SELECT barcode FROM products
             WHERE tenant_id = ?1 AND is_active = 1 AND id != ?2 AND barcode = ?3
             LIMIT 1",
            params![tenant_id, excl, code],
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT barcode FROM products
             WHERE tenant_id = ?1 AND is_active = 1 AND barcode = ?2
             LIMIT 1",
            params![tenant_id, code],
            |r| r.get(0),
        )
        .optional()?
    };
    if let Some(bc) = prod_conflict {
        return Err(ProductWriteError::BarcodeConflict { barcode: bc });
    }

    let pkg_conflict: Option<String> = if let Some(excl) = exclude_product_id {
        tx.query_row(
            "SELECT uxp.barcode
             FROM unit_x_product uxp
             INNER JOIN products p ON p.id = uxp.product_id
             WHERE p.tenant_id = ?1 AND p.is_active = 1 AND p.id != ?2 AND uxp.barcode = ?3
             LIMIT 1",
            params![tenant_id, excl, code],
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT uxp.barcode
             FROM unit_x_product uxp
             INNER JOIN products p ON p.id = uxp.product_id
             WHERE p.tenant_id = ?1 AND p.is_active = 1 AND uxp.barcode = ?2
             LIMIT 1",
            params![tenant_id, code],
            |r| r.get(0),
        )
        .optional()?
    };
    if let Some(bc) = pkg_conflict {
        return Err(ProductWriteError::BarcodeConflict { barcode: bc });
    }
    Ok(())
}

fn resolve_tax_rate(
    conn: &Connection,
    tenant_id: &str,
    vat_rate_id: Option<&str>,
    fallback_tax_rate: f64,
    fallback_tax_kind: &str,
) -> Result<(Option<String>, f64, String), ProductWriteError> {
    let Some(vid) = vat_rate_id.filter(|s| !s.is_empty()) else {
        return Ok((None, fallback_tax_rate, fallback_tax_kind.to_string()));
    };
    let row: Option<(String, f64, String)> = conn
        .query_row(
            "SELECT id, rate, kind FROM vat_rates WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![vid, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, rate, kind)) = row else {
        return Err(ProductWriteError::VatRateNotFound);
    };
    Ok((Some(id), rate, kind))
}

fn resolve_category_id(
    conn: &Connection,
    tenant_id: &str,
    category_id: Option<&str>,
) -> Result<Option<String>, ProductWriteError> {
    let Some(cid) = category_id.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM categories WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![cid, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    found.ok_or(ProductWriteError::CategoryNotFound).map(Some)
}

fn resolve_location_id(
    conn: &Connection,
    tenant_id: &str,
    location_id: Option<&str>,
) -> Result<Option<String>, ProductWriteError> {
    let Some(lid) = location_id.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let found: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT id, is_active FROM locations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![lid, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match found {
        Some((id, is_active)) if is_active != Some(0) => Ok(Some(id)),
        _ => Err(ProductWriteError::LocationNotFound),
    }
}

pub(crate) fn get_or_create_default_unit_id_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    now: &str,
) -> Result<String, ProductWriteError> {
    let mut stmt =
        tx.prepare("SELECT id, abbreviation, is_active FROM units WHERE tenant_id = ?1")?;
    let units: Vec<(String, String, Option<i64>)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if let Some((id, _, _)) = units
        .iter()
        .find(|(_, abbr, act)| abbr == "UND" && *act != Some(0))
    {
        return Ok(id.clone());
    }
    if let Some((id, _, _)) = units.iter().find(|(_, _, act)| *act != Some(0)) {
        return Ok(id.clone());
    }

    let created_id = nanoid_21();
    tx.execute(
        "INSERT INTO units (id, tenant_id, name, abbreviation, is_active, created_at, updated_at)
         VALUES (?1, ?2, 'Unidad', 'UND', 1, ?3, ?3)",
        params![created_id, tenant_id, now],
    )?;
    Ok(created_id)
}

fn get_primary_site_id_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
) -> Result<Option<String>, ProductWriteError> {
    Ok(tx
        .query_row(
            "SELECT id FROM sites
             WHERE tenant_id = ?1 AND is_active = 1
             ORDER BY created_at ASC, id ASC
             LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?)
}

fn money_to_cents_i64(amount: f64) -> i64 {
    (round_money(amount) * 100.0).round() as i64
}

pub(crate) fn legacy_component_key(
    vat_rate_id: Option<&str>,
    tax_kind: &str,
    tax_rate: f64,
) -> String {
    match vat_rate_id {
        Some(vid) => format!("vat:{vid}"),
        None => format!("legacy:{tax_kind}:{tax_rate:.6}"),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn create_product_fast_path_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    ctx_site_id: Option<&str>,
    input: &CreateProductInput,
    raw_input: &Value,
) -> Result<ProductDetail, ProductWriteError> {
    if !is_create_product_fast_path(input) {
        return Err(ProductWriteError::FallbackToFastify);
    }

    if !input.tracks_stock && input.stock.abs() > STOCK_EPSILON {
        return Err(ProductWriteError::ServiceRequiresZeroStock);
    }
    if has_invalid_gs1_check_digit(input.barcode.as_deref()) {
        return Err(ProductWriteError::BarcodeCheckDigitInvalid);
    }

    let existing_sku: Option<String> = conn
        .query_row(
            "SELECT id FROM products WHERE tenant_id = ?1 AND sku = ?2 LIMIT 1",
            params![tenant_id, input.sku],
            |r| r.get(0),
        )
        .optional()?;
    if existing_sku.is_some() {
        return Err(ProductWriteError::SkuConflict);
    }

    let pricing = normalize_product_pricing(
        input.cost,
        input.price,
        input.price2,
        input.price3,
        Some(input.margin_percent1),
        Some(input.margin_percent2),
        Some(input.margin_percent3),
        Some(input.margin_amount1),
        Some(input.margin_amount2),
        Some(input.margin_amount3),
    );
    let (vat_rate_id, tax_rate, tax_kind) = resolve_tax_rate(
        conn,
        tenant_id,
        input.vat_rate_id.as_deref(),
        input.tax_rate,
        "iva",
    )?;
    let resolved_location_id = resolve_location_id(conn, tenant_id, input.location_id.as_deref())?;
    let resolved_category_id = resolve_category_id(conn, tenant_id, input.category_id.as_deref())?;
    let fraction = resolve_fraction_policy(
        Some(input.sell_by_fraction),
        Some(input.fraction_step),
        Some(input.fraction_minimum),
        FractionPolicy {
            sell_by_fraction: false,
            fraction_step: None,
            fraction_minimum: None,
        },
    )?;

    let product_currency_code = resolve_tenant_currency_code(conn, tenant_id)?;
    let opening_initial_cost = if input.initial_cost > 0.0 || input.stock <= 0.0 {
        round_money(input.initial_cost)
    } else {
        pricing.cost
    };
    let normalized_barcode = normalize_barcode(input.barcode.as_deref());
    let now = now_iso_utc();
    let id = nanoid_21();
    let opening_movement_id = if input.stock > 0.0 {
        Some(nanoid_21())
    } else {
        None
    };

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if input.is_active {
        assert_unique_product_barcode_in_tx(&tx, tenant_id, None, normalized_barcode.as_deref())?;
    }

    let default_unit_id = get_or_create_default_unit_id_in_tx(&tx, tenant_id, &now)?;

    tx.execute(
        "INSERT INTO products (
            id, tenant_id, name, sku, description, category_id,
            price, price2, price3, cost,
            margin_percent1, margin_percent2, margin_percent3,
            margin_amount1, margin_amount2, margin_amount3,
            tax_rate, tax_kind, vat_rate_id, provider_id, location_id,
            initial_cost, currency_code, min_stock,
            sell_by_fraction, fraction_step, fraction_minimum,
            tracks_stock, tracks_lots, tracks_serials,
            is_returnable_container, returnable_deposit_amount,
            is_active, barcode, image_url,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10,
            ?11, ?12, ?13,
            ?14, ?15, ?16,
            ?17, ?18, ?19, NULL, ?20,
            ?21, ?22, ?23,
            ?24, ?25, ?26,
            ?27, 0, 0,
            0, 0,
            ?28, ?29, ?30,
            'pending', 1, ?31, ?31
         )",
        params![
            id,
            tenant_id,
            input.name,
            input.sku,
            input.description,
            resolved_category_id,
            pricing.price,
            pricing.price2,
            pricing.price3,
            pricing.cost,
            pricing.margin_percent1,
            pricing.margin_percent2,
            pricing.margin_percent3,
            pricing.margin_amount1,
            pricing.margin_amount2,
            pricing.margin_amount3,
            tax_rate,
            tax_kind,
            vat_rate_id,
            resolved_location_id,
            opening_initial_cost,
            product_currency_code,
            input.min_stock,
            i64::from(fraction.sell_by_fraction),
            fraction.fraction_step,
            fraction.fraction_minimum,
            i64::from(input.tracks_stock),
            i64::from(input.is_active),
            normalized_barcode,
            input.image_url,
            now,
        ],
    )?;

    let create_audit_after = json!({
        "name": input.name,
        "sku": input.sku,
        "barcode": normalized_barcode,
        "categoryId": resolved_category_id,
        "price": pricing.price,
        "price2": pricing.price2,
        "price3": pricing.price3,
        "cost": pricing.cost,
        "initialCost": opening_initial_cost,
        "taxRate": tax_rate,
        "taxKind": tax_kind,
        "vatRateId": vat_rate_id,
        "isActive": input.is_active,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "product.create",
            resource_type: "product",
            resource_id: &id,
            before: None,
            after: Some(&create_audit_after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: Some(&now),
        },
    )?;

    // Default base unit assignment
    tx.execute(
        "INSERT INTO unit_x_product (
            id, product_id, unit_id, equivalence, price, price2, price3,
            is_base, barcode, created_at, updated_at
         ) VALUES (?1, ?2, ?3, 1, ?4, 0, 0, 1, NULL, ?5, ?5)",
        params![nanoid_21(), id, default_unit_id, pricing.price, now],
    )?;

    // Single legacy/VAT tax component row
    let comp_key = legacy_component_key(vat_rate_id.as_deref(), &tax_kind, tax_rate);
    tx.execute(
        "INSERT INTO product_tax_components (
            id, tenant_id, product_id, component_key, vat_rate_id,
            tax_kind, tax_rate, position, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8)",
        params![
            nanoid_21(),
            tenant_id,
            id,
            comp_key,
            vat_rate_id,
            tax_kind,
            tax_rate,
            now,
        ],
    )?;

    // Validate explicit siteId when supplied
    if let Some(ref req_site_id) = input.site_id {
        let site_row: Option<Option<i64>> = tx
            .query_row(
                "SELECT is_active FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![req_site_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        match site_row {
            None => return Err(ProductWriteError::SiteNotFound),
            Some(Some(0)) => return Err(ProductWriteError::SiteInactive),
            Some(_) => {}
        }
    }

    if input.stock > 0.0
        && let Some(ref mv_id) = opening_movement_id
    {
        let opening_site_id = match input.site_id.as_deref().or(ctx_site_id) {
            Some(sid) => sid.to_string(),
            None => get_primary_site_id_in_tx(&tx, tenant_id)?
                .ok_or(ProductWriteError::OpeningStockSiteRequired)?,
        };

        tx.execute(
            "INSERT INTO inventory_balances (
                id, tenant_id, site_id, product_id, on_hand, reserved,
                sync_status, sync_version, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 0, 'pending', 1, ?6, ?6)",
            params![
                nanoid_21(),
                tenant_id,
                opening_site_id,
                id,
                input.stock,
                now
            ],
        )?;

        let inv_delta_cents = money_to_cents_i64(input.stock * opening_initial_cost);
        let cogs_delta_cents = money_to_cents_i64(input.stock * pricing.cost);
        tx.execute(
            "UPDATE products
             SET inventory_value_cents = ?1,
                 cogs_value_cents = ?2,
                 valuation_quantity = ?3,
                 valuation_version = 1
             WHERE tenant_id = ?4 AND id = ?5",
            params![
                inv_delta_cents,
                cogs_delta_cents,
                input.stock,
                tenant_id,
                id
            ],
        )?;

        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type,
                inventory_value_delta_cents, cogs_value_delta_cents,
                quantity, previous_stock, new_stock, reference, notes,
                created_by, sync_status, sync_version, created_at
             ) VALUES (
                ?1, ?2, ?3, ?4, 'adjustment',
                ?5, ?6,
                ?7, 0, ?7, 'product-create', 'Opening stock from product creation',
                ?8, 'pending', 1, ?9
             )",
            params![
                mv_id,
                tenant_id,
                id,
                opening_site_id,
                inv_delta_cents,
                cogs_delta_cents,
                input.stock,
                actor_id,
                now,
            ],
        )?;

        let before_stock = json!({ "stock": 0 });
        let after_stock = json!({ "stock": input.stock });
        let stock_meta = json!({
            "delta": input.stock,
            "siteId": opening_site_id,
            "movementId": mv_id,
            "source": "product_create",
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "inventory.adjust_stock",
                resource_type: "product",
                resource_id: &id,
                before: Some(&before_stock),
                after: Some(&after_stock),
                metadata: Some(&stock_meta),
                operation_id: None,
                id: None,
                created_at: Some(&now),
            },
        )?;

        let mv_sync = json!({
            "inventoryValueDeltaCents": inv_delta_cents,
            "cogsValueDeltaCents": cogs_delta_cents,
            "siteId": opening_site_id,
            "id": mv_id,
            "productId": id,
            "quantity": input.stock,
            "newStock": input.stock,
        });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "inventory_movements",
                entity_id: mv_id,
                operation: "create",
                data: &mv_sync,
                device_id: None,
                idempotency_key: None,
                operation_id: None,
            },
        )?;
    }

    let mut sync_obj = validated_payload(input, raw_input)?;
    sync_obj.remove("pharmacy");
    sync_obj.remove("siteId");
    sync_obj.insert("id".to_string(), json!(id));
    sync_obj.insert("barcode".to_string(), json!(normalized_barcode));
    sync_obj.insert("cost".to_string(), json!(pricing.cost));
    sync_obj.insert("price".to_string(), json!(pricing.price));
    sync_obj.insert("price2".to_string(), json!(pricing.price2));
    sync_obj.insert("price3".to_string(), json!(pricing.price3));
    sync_obj.insert("marginPercent1".to_string(), json!(pricing.margin_percent1));
    sync_obj.insert("marginPercent2".to_string(), json!(pricing.margin_percent2));
    sync_obj.insert("marginPercent3".to_string(), json!(pricing.margin_percent3));
    sync_obj.insert("marginAmount1".to_string(), json!(pricing.margin_amount1));
    sync_obj.insert("marginAmount2".to_string(), json!(pricing.margin_amount2));
    sync_obj.insert("marginAmount3".to_string(), json!(pricing.margin_amount3));
    sync_obj.insert("taxRate".to_string(), json!(tax_rate));
    sync_obj.insert("taxKind".to_string(), json!(tax_kind));
    sync_obj.insert("vatRateId".to_string(), json!(vat_rate_id));
    sync_obj.insert("providerId".to_string(), Value::Null);
    sync_obj.insert("locationId".to_string(), json!(resolved_location_id));
    sync_obj.insert(
        "sellByFraction".to_string(),
        json!(fraction.sell_by_fraction),
    );
    sync_obj.insert("fractionStep".to_string(), json!(fraction.fraction_step));
    sync_obj.insert(
        "fractionMinimum".to_string(),
        json!(fraction.fraction_minimum),
    );
    sync_obj.insert("providerAssignments".to_string(), json!([]));
    sync_obj.insert(
        "unitAssignments".to_string(),
        json!([{
            "unitId": default_unit_id,
            "equivalence": 1,
            "price": pricing.price,
            "price2": 0,
            "price3": 0,
            "isBase": true,
        }]),
    );
    sync_obj.insert(
        "taxComponents".to_string(),
        json!([{
            "componentKey": comp_key,
            "vatRateId": vat_rate_id,
            "taxKind": tax_kind,
            "taxRate": tax_rate,
            "position": 0,
        }]),
    );
    let sync_payload = Value::Object(sync_obj);
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: &id,
            operation: "create",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    tx.commit()?;

    get_product_by_id(conn, tenant_id, Some("admin"), &id, None)?.ok_or(ProductWriteError::NotFound)
}

struct ExistingProductSnapshot {
    name: String,
    sku: String,
    description: Option<String>,
    category_id: Option<String>,
    price: f64,
    price2: f64,
    price3: f64,
    cost: f64,
    margin_percent1: Option<f64>,
    margin_percent2: Option<f64>,
    margin_percent3: Option<f64>,
    margin_amount1: Option<f64>,
    margin_amount2: Option<f64>,
    margin_amount3: Option<f64>,
    tax_rate: f64,
    tax_kind: String,
    vat_rate_id: Option<String>,
    location_id: Option<String>,
    initial_cost: f64,
    min_stock: f64,
    sell_by_fraction: bool,
    fraction_step: Option<f64>,
    fraction_minimum: Option<f64>,
    tracks_lots: bool,
    tracks_serials: bool,
    catalog_type: String,
    is_active: bool,
    barcode: Option<String>,
    image_url: Option<String>,
    version: i64,
    sync_version: i64,
    tracks_stock: bool,
}

fn read_existing_product(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<ExistingProductSnapshot>, DbError> {
    Ok(conn
        .query_row(
            "SELECT name, sku, description, category_id,
                    price, price2, price3, cost,
                    margin_percent1, margin_percent2, margin_percent3,
                    margin_amount1, margin_amount2, margin_amount3,
                    tax_rate, tax_kind, vat_rate_id, location_id,
                    initial_cost, min_stock,
                    sell_by_fraction, fraction_step, fraction_minimum,
                    tracks_lots, tracks_serials, catalog_type,
                    is_active, barcode, image_url, version, sync_version, tracks_stock
             FROM products
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, tenant_id],
            |r| {
                Ok(ExistingProductSnapshot {
                    name: r.get(0)?,
                    sku: r.get(1)?,
                    description: r.get(2)?,
                    category_id: r.get(3)?,
                    price: r.get(4)?,
                    price2: r.get(5)?,
                    price3: r.get(6)?,
                    cost: r.get(7)?,
                    margin_percent1: r.get(8)?,
                    margin_percent2: r.get(9)?,
                    margin_percent3: r.get(10)?,
                    margin_amount1: r.get(11)?,
                    margin_amount2: r.get(12)?,
                    margin_amount3: r.get(13)?,
                    tax_rate: r.get(14)?,
                    tax_kind: r.get(15)?,
                    vat_rate_id: r.get(16)?,
                    location_id: r.get(17)?,
                    initial_cost: r.get::<_, Option<f64>>(18)?.unwrap_or(0.0),
                    min_stock: r.get(19)?,
                    sell_by_fraction: r.get::<_, i64>(20)? != 0,
                    fraction_step: r.get(21)?,
                    fraction_minimum: r.get(22)?,
                    tracks_lots: r.get::<_, i64>(23)? != 0,
                    tracks_serials: r.get::<_, i64>(24)? != 0,
                    catalog_type: r.get(25)?,
                    is_active: r.get::<_, Option<i64>>(26)?.unwrap_or(1) != 0,
                    barcode: r.get(27)?,
                    image_url: r.get(28)?,
                    version: r.get(29)?,
                    sync_version: r.get::<_, Option<i64>>(30)?.unwrap_or(0),
                    tracks_stock: r.get(31)?,
                })
            },
        )
        .optional()?)
}

fn stored_units_are_valid(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    product_barcode: Option<&str>,
) -> Result<bool, DbError> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(uxp.is_base), 0) = 1
            AND COALESCE(SUM(uxp.is_base = 1 AND uxp.equivalence <> 1), 0) = 0
            AND COALESCE(SUM(u.id IS NULL OR COALESCE(u.is_active, 1) = 0), 0) = 0
            AND COALESCE(SUM(uxp.is_base = 0 AND TRIM(uxp.barcode) = TRIM(?3)), 0) = 0
            AND COUNT(NULLIF(TRIM(uxp.barcode), ''))
                = COUNT(DISTINCT NULLIF(TRIM(uxp.barcode), ''))
         FROM unit_x_product uxp
         LEFT JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1
         WHERE uxp.product_id = ?2",
        params![tenant_id, product_id, product_barcode],
        |r| r.get(0),
    )?)
}

fn read_unit_assignments_payload(
    conn: &Connection,
    product_id: &str,
) -> Result<Vec<Value>, DbError> {
    Ok(conn
        .prepare(
            "SELECT unit_id, equivalence, price, price2, price3, is_base, barcode
             FROM unit_x_product WHERE product_id = ?1",
        )?
        .query_map(params![product_id], |r| {
            Ok(json!({
                "unitId": r.get::<_, String>(0)?,
                "equivalence": r.get::<_, f64>(1)?,
                "price": round_money(r.get(2)?),
                "price2": round_money(r.get(3)?),
                "price3": round_money(r.get(4)?),
                "isBase": r.get::<_, bool>(5)?,
                "barcode": r.get::<_, Option<String>>(6)?,
            }))
        })?
        .collect::<Result<_, _>>()?)
}

fn read_stored_tax_components(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
) -> Result<Vec<Value>, DbError> {
    Ok(conn
        .prepare(
            "SELECT component_key, vat_rate_id, tax_kind, tax_rate, position
             FROM product_tax_components
             WHERE tenant_id = ?1 AND product_id = ?2 ORDER BY position",
        )?
        .query_map(params![tenant_id, product_id], |r| {
            Ok(json!({
                "productId": product_id,
                "componentKey": r.get::<_, String>(0)?,
                "vatRateId": r.get::<_, Option<String>>(1)?,
                "taxKind": r.get::<_, String>(2)?,
                "taxRate": r.get::<_, f64>(3)?,
                "position": r.get::<_, i64>(4)?,
            }))
        })?
        .collect::<Result<_, _>>()?)
}

/// The stored components with their product, or the single one a new rate or an older
/// product implies, as Fastify sends them.
fn read_tax_components_payload(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    replaced: bool,
    (vat_rate_id, tax_kind, tax_rate): (Option<&str>, &str, f64),
) -> Result<Vec<Value>, DbError> {
    let rows = read_stored_tax_components(conn, tenant_id, product_id)?;
    if !replaced && !rows.is_empty() {
        return Ok(rows);
    }
    Ok(vec![json!({
        "componentKey": legacy_component_key(vat_rate_id, tax_kind, tax_rate),
        "vatRateId": vat_rate_id,
        "taxKind": tax_kind,
        "taxRate": tax_rate,
        "position": 0,
    })])
}

/// Queues the stored product with the fields a barcode edit sends.
pub(crate) fn enqueue_stored_product_update(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_id: &str,
) -> Result<(), DbError> {
    const NUMBERS: [&str; 14] = [
        "price",
        "price2",
        "price3",
        "cost",
        "marginPercent1",
        "marginPercent2",
        "marginPercent3",
        "marginAmount1",
        "marginAmount2",
        "marginAmount3",
        "taxRate",
        "fractionStep",
        "fractionMinimum",
        "syncVersion",
    ];
    let mut data = tx.query_row(
        "SELECT price, price2, price3, cost,
                margin_percent1, margin_percent2, margin_percent3,
                margin_amount1, margin_amount2, margin_amount3,
                tax_rate, fraction_step, fraction_minimum, sync_version,
                updated_at, sync_status, version, tax_kind, vat_rate_id, sell_by_fraction,
                tracks_stock, tracks_lots, tracks_serials, barcode
         FROM products WHERE id = ?1 AND tenant_id = ?2",
        params![product_id, tenant_id],
        |r| {
            let mut data = json!({
                "id": product_id,
                "updatedAt": r.get::<_, Option<String>>(14)?,
                "syncStatus": r.get::<_, Option<String>>(15)?,
                "version": r.get::<_, i64>(16)?,
                "taxKind": r.get::<_, String>(17)?,
                "vatRateId": r.get::<_, Option<String>>(18)?,
                "sellByFraction": r.get::<_, bool>(19)?,
                "tracksStock": r.get::<_, bool>(20)?,
                "tracksLots": r.get::<_, bool>(21)?,
                "tracksSerials": r.get::<_, bool>(22)?,
                "barcode": r.get::<_, Option<String>>(23)?,
            });
            for (index, name) in NUMBERS.into_iter().enumerate() {
                data[name] = json!(r.get::<_, Option<f64>>(index)?);
            }
            Ok(data)
        },
    )?;
    data["unitAssignments"] = json!(read_unit_assignments_payload(tx, product_id)?);
    data["taxComponents"] = json!(read_stored_tax_components(tx, tenant_id, product_id)?);
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: product_id,
            operation: "update",
            data: &crate::audit::normalize_js_json(&data),
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    Ok(())
}

pub fn update_product_fast_path_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    input: &UpdateProductInput,
) -> Result<ProductDetail, ProductWriteError> {
    if !is_update_product_fast_path_input(input) {
        return Err(ProductWriteError::FallbackToFastify);
    }

    let existing =
        read_existing_product(conn, tenant_id, &input.id)?.ok_or(ProductWriteError::NotFound)?;

    // Vertical/complex products fall back cleanly to Fastify.
    if existing.catalog_type != "standard" || existing.tracks_lots || existing.tracks_serials {
        return Err(ProductWriteError::FallbackToFastify);
    }
    let has_pharmacy: Option<String> = conn
        .query_row(
            "SELECT product_id FROM pharmacy_product_profiles
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, input.id],
            |r| r.get(0),
        )
        .optional()?;
    if has_pharmacy.is_some() {
        return Err(ProductWriteError::FallbackToFastify);
    }
    let tax_comp_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM product_tax_components WHERE tenant_id = ?1 AND product_id = ?2",
        params![tenant_id, input.id],
        |r| r.get(0),
    )?;
    if tax_comp_count > 1 && (input.vat_rate_id.is_some() || input.tax_rate.is_some()) {
        return Err(ProductWriteError::FallbackToFastify);
    }

    if let Some(ref opt_bc) = input.barcode {
        let next_trim = opt_bc.as_deref().map(str::trim);
        let prev_trim = existing.barcode.as_deref().map(str::trim);
        if next_trim != prev_trim && has_invalid_gs1_check_digit(opt_bc.as_deref()) {
            return Err(ProductWriteError::BarcodeCheckDigitInvalid);
        }
    }

    if let Some(ref new_sku) = input.sku
        && new_sku != &existing.sku
    {
        let dup: Option<String> = conn
            .query_row(
                "SELECT id FROM products WHERE tenant_id = ?1 AND sku = ?2 LIMIT 1",
                params![tenant_id, new_sku],
                |r| r.get(0),
            )
            .optional()?;
        if dup.is_some() {
            return Err(ProductWriteError::SkuConflict);
        }
    }

    let pricing = normalize_product_pricing(
        existing.cost,
        input.price.unwrap_or(existing.price),
        input.price2.unwrap_or(existing.price2),
        input.price3.unwrap_or(existing.price3),
        input.margin_percent1.or(existing.margin_percent1),
        input.margin_percent2.or(existing.margin_percent2),
        input.margin_percent3.or(existing.margin_percent3),
        input.margin_amount1.or(existing.margin_amount1),
        input.margin_amount2.or(existing.margin_amount2),
        input.margin_amount3.or(existing.margin_amount3),
    );

    let tax_changed = input.vat_rate_id.is_some() || input.tax_rate.is_some();
    let (next_vat_rate_id, next_tax_rate, next_tax_kind) = if tax_changed {
        let target_vid = match &input.vat_rate_id {
            Some(opt) => opt.as_deref(),
            None => existing.vat_rate_id.as_deref(),
        };
        let fallback_kind = if matches!(&input.vat_rate_id, Some(None)) {
            "iva"
        } else {
            &existing.tax_kind
        };
        resolve_tax_rate(
            conn,
            tenant_id,
            target_vid,
            input.tax_rate.unwrap_or(existing.tax_rate),
            fallback_kind,
        )?
    } else {
        (
            existing.vat_rate_id.clone(),
            existing.tax_rate,
            existing.tax_kind.clone(),
        )
    };

    let next_location_id = match &input.location_id {
        Some(opt) => resolve_location_id(conn, tenant_id, opt.as_deref())?,
        None => existing.location_id.clone(),
    };
    let next_category_id = match &input.category_id {
        Some(opt) => resolve_category_id(conn, tenant_id, opt.as_deref())?,
        None => existing.category_id.clone(),
    };
    let fraction = resolve_fraction_policy(
        input.sell_by_fraction,
        input.fraction_step,
        input.fraction_minimum,
        FractionPolicy {
            sell_by_fraction: existing.sell_by_fraction,
            fraction_step: existing.fraction_step,
            fraction_minimum: existing.fraction_minimum,
        },
    )?;

    let next_name = input.name.clone().unwrap_or_else(|| existing.name.clone());
    let next_sku = input.sku.clone().unwrap_or_else(|| existing.sku.clone());
    let next_description = input
        .description
        .clone()
        .unwrap_or_else(|| existing.description.clone());
    let next_min_stock = input.min_stock.unwrap_or(existing.min_stock);
    let next_is_active = input.is_active.unwrap_or(existing.is_active);
    let next_barcode = match &input.barcode {
        Some(opt) => normalize_barcode(opt.as_deref()),
        None => existing.barcode.clone(),
    };
    let next_image_url = input
        .image_url
        .clone()
        .unwrap_or_else(|| existing.image_url.clone());

    let now = now_iso_utc();
    let next_version = input.version + 1;
    let next_sync_version = existing.sync_version + 1;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current =
        read_existing_product(&tx, tenant_id, &input.id)?.ok_or(ProductWriteError::NotFound)?;

    if (current.cost - existing.cost).abs() > 1e-9
        || (current.initial_cost - existing.initial_cost).abs() > 1e-9
    {
        return Err(ProductWriteError::InventoryValueChanged);
    }
    if current.version != input.version {
        return Err(ProductWriteError::StaleVersion {
            expected: input.version,
        });
    }
    // Fastify revalidates the stored units on every edit and owns those errors.
    if !stored_units_are_valid(&tx, tenant_id, &input.id, next_barcode.as_deref())? {
        return Err(ProductWriteError::FallbackToFastify);
    }
    if next_is_active {
        assert_unique_product_barcode_in_tx(
            &tx,
            tenant_id,
            Some(&input.id),
            next_barcode.as_deref(),
        )?;
        // When reactivating an inactive product, also verify none of its
        // package barcodes collide with currently active products.
        if !existing.is_active {
            let mut pkg_stmt = tx.prepare(
                "SELECT barcode FROM unit_x_product
                 WHERE product_id = ?1 AND barcode IS NOT NULL AND trim(barcode) <> ''",
            )?;
            let pkg_barcodes: Vec<String> = pkg_stmt
                .query_map(params![input.id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(pkg_stmt);
            for pkg_bc in &pkg_barcodes {
                assert_unique_product_barcode_in_tx(
                    &tx,
                    tenant_id,
                    Some(&input.id),
                    Some(pkg_bc.as_str()),
                )?;
            }
        }
    }

    let changed = tx.execute(
        "UPDATE products
         SET name = ?1, sku = ?2, description = ?3, category_id = ?4,
             price = ?5, price2 = ?6, price3 = ?7,
             margin_percent1 = ?8, margin_percent2 = ?9, margin_percent3 = ?10,
             margin_amount1 = ?11, margin_amount2 = ?12, margin_amount3 = ?13,
             tax_rate = ?14, tax_kind = ?15, vat_rate_id = ?16, location_id = ?17,
             min_stock = ?18, sell_by_fraction = ?19, fraction_step = ?20,
             fraction_minimum = ?21, is_active = ?22, barcode = ?23, image_url = ?24,
             updated_at = ?25, sync_status = 'pending', sync_version = ?26, version = ?27
         WHERE id = ?28 AND tenant_id = ?29 AND version = ?30",
        params![
            next_name,
            next_sku,
            next_description,
            next_category_id,
            pricing.price,
            pricing.price2,
            pricing.price3,
            pricing.margin_percent1,
            pricing.margin_percent2,
            pricing.margin_percent3,
            pricing.margin_amount1,
            pricing.margin_amount2,
            pricing.margin_amount3,
            next_tax_rate,
            next_tax_kind,
            next_vat_rate_id,
            next_location_id,
            next_min_stock,
            i64::from(fraction.sell_by_fraction),
            fraction.fraction_step,
            fraction.fraction_minimum,
            i64::from(next_is_active),
            next_barcode,
            next_image_url,
            now,
            next_sync_version,
            next_version,
            input.id,
            tenant_id,
            input.version,
        ],
    )?;
    if changed == 0 {
        return Err(ProductWriteError::StaleVersion {
            expected: input.version,
        });
    }

    if tax_changed {
        let comp_key =
            legacy_component_key(next_vat_rate_id.as_deref(), &next_tax_kind, next_tax_rate);
        tx.execute(
            "DELETE FROM product_tax_components WHERE tenant_id = ?1 AND product_id = ?2",
            params![tenant_id, input.id],
        )?;
        tx.execute(
            "INSERT INTO product_tax_components (
                id, tenant_id, product_id, component_key, vat_rate_id,
                tax_kind, tax_rate, position, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8)",
            params![
                nanoid_21(),
                tenant_id,
                input.id,
                comp_key,
                next_vat_rate_id,
                next_tax_kind,
                next_tax_rate,
                now,
            ],
        )?;
    }

    // Build productAuditDiff (only changed audited fields)
    let mut before_diff = Map::new();
    let mut after_diff = Map::new();
    let mut diff_field = |k: &str, old_v: Value, new_v: Value| {
        if old_v != new_v {
            before_diff.insert(k.to_string(), old_v);
            after_diff.insert(k.to_string(), new_v);
        }
    };
    diff_field("name", json!(current.name), json!(next_name));
    diff_field("sku", json!(current.sku), json!(next_sku));
    diff_field("barcode", json!(current.barcode), json!(next_barcode));
    diff_field(
        "categoryId",
        json!(current.category_id),
        json!(next_category_id),
    );
    diff_field("price", json!(current.price), json!(pricing.price));
    diff_field("price2", json!(current.price2), json!(pricing.price2));
    diff_field("price3", json!(current.price3), json!(pricing.price3));
    diff_field("taxRate", json!(current.tax_rate), json!(next_tax_rate));
    diff_field("taxKind", json!(current.tax_kind), json!(next_tax_kind));
    diff_field(
        "vatRateId",
        json!(current.vat_rate_id),
        json!(next_vat_rate_id),
    );
    diff_field("isActive", json!(current.is_active), json!(next_is_active));

    if !before_diff.is_empty() {
        let before_val = Value::Object(before_diff);
        let after_val = Value::Object(after_diff);
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "product.update",
                resource_type: "product",
                resource_id: &input.id,
                before: Some(&before_val),
                after: Some(&after_val),
                metadata: Some(&json!({ "name": next_name })),
                operation_id: None,
                id: None,
                created_at: Some(&now),
            },
        )?;
    }

    let mut sync_payload = json!({
        "id": input.id,
        "updatedAt": now,
        "syncStatus": "pending",
        "syncVersion": next_sync_version,
        "version": next_version,
        "price": pricing.price,
        "price2": pricing.price2,
        "price3": pricing.price3,
        "cost": pricing.cost,
        "marginPercent1": pricing.margin_percent1,
        "marginPercent2": pricing.margin_percent2,
        "marginPercent3": pricing.margin_percent3,
        "marginAmount1": pricing.margin_amount1,
        "marginAmount2": pricing.margin_amount2,
        "marginAmount3": pricing.margin_amount3,
        "taxRate": next_tax_rate,
        "taxKind": next_tax_kind,
        "vatRateId": next_vat_rate_id,
        "sellByFraction": fraction.sell_by_fraction,
        "fractionStep": fraction.fraction_step,
        "fractionMinimum": fraction.fraction_minimum,
        "tracksStock": existing.tracks_stock,
        "tracksLots": existing.tracks_lots,
        "tracksSerials": existing.tracks_serials,
        "unitAssignments": read_unit_assignments_payload(&tx, &input.id)?,
        "taxComponents": read_tax_components_payload(
            &tx,
            tenant_id,
            &input.id,
            tax_changed,
            (next_vat_rate_id.as_deref(), &next_tax_kind, next_tax_rate),
        )?,
    });
    // Like Fastify, optional columns travel only when the caller sent them.
    for (sent, key, value) in [
        (input.name.is_some(), "name", json!(next_name)),
        (input.sku.is_some(), "sku", json!(next_sku)),
        (
            input.description.is_some(),
            "description",
            json!(next_description),
        ),
        (
            input.category_id.is_some(),
            "categoryId",
            json!(next_category_id),
        ),
        (
            input.location_id.is_some(),
            "locationId",
            json!(next_location_id),
        ),
        (input.min_stock.is_some(), "minStock", json!(next_min_stock)),
        (input.is_active.is_some(), "isActive", json!(next_is_active)),
        (input.barcode.is_some(), "barcode", json!(next_barcode)),
        (input.image_url.is_some(), "imageUrl", json!(next_image_url)),
    ] {
        if sent {
            sync_payload[key] = value;
        }
    }
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: &input.id,
            operation: "update",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    tx.commit()?;

    get_product_by_id(conn, tenant_id, Some("admin"), &input.id, None)?
        .ok_or(ProductWriteError::NotFound)
}

pub fn delete_product_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    id: &str,
) -> Result<(), ProductWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    type DeleteProductRow = (String, String, Option<i64>, i64, Option<i64>);
    let existing: Option<DeleteProductRow> = tx
        .query_row(
            "SELECT name, sku, is_active, version, sync_version
             FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((name, sku, is_active_raw, version, sync_version_raw)) = existing else {
        return Err(ProductWriteError::NotFound);
    };
    let is_active = is_active_raw.unwrap_or(1) != 0;
    if !is_active {
        tx.commit()?;
        return Ok(());
    }

    let now = now_iso_utc();
    let next_version = version + 1;
    let next_sync_version = sync_version_raw.unwrap_or(0) + 1;

    tx.execute(
        "UPDATE products
         SET is_active = 0, updated_at = ?1, version = ?2,
             sync_status = 'pending', sync_version = ?3
         WHERE id = ?4 AND tenant_id = ?5",
        params![now, next_version, next_sync_version, id, tenant_id],
    )?;

    let sync_payload = json!({
        "id": id,
        "isActive": false,
        "updatedAt": now,
        "version": next_version,
        "syncStatus": "pending",
        "syncVersion": next_sync_version,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: id,
            operation: "update",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let before = json!({ "name": name, "sku": sku, "isActive": is_active });
    let after = json!({ "isActive": false });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "product.delete",
            resource_type: "product",
            resource_id: id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: Some(&now),
        },
    )?;

    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gs1_check_digit_matches_shared_test_vectors() {
        for valid in [
            "7701234567897",
            "96385074",
            "036000291452",
            "10001",
            "ABC12345",
            "",
        ] {
            assert!(!has_invalid_gs1_check_digit(Some(valid)), "{valid}");
        }
        for invalid in [
            "7701234567890",
            "96385071",
            "036000291453",
            " 7701234567891 ",
        ] {
            assert!(has_invalid_gs1_check_digit(Some(invalid)), "{invalid}");
        }
    }

    #[test]
    fn pricing_normalization_matches_ts_margins() {
        let p = normalize_product_pricing(
            14_000.0, 22_500.0, 20_000.0, 0.0, None, None, None, None, None, None,
        );
        assert_eq!(p.cost, 14_000.0);
        assert_eq!(p.price, 22_500.0);
        assert_eq!(p.margin_amount1, 8_500.0);
        assert_eq!(p.margin_percent1, 60.71);
        assert_eq!(p.price2, 20_000.0);
        assert_eq!(p.margin_amount2, 6_000.0);
        assert_eq!(p.margin_percent2, 42.86);
        assert_eq!(p.price3, 0.0);
        assert_eq!(p.margin_amount3, 0.0);
        assert_eq!(p.margin_percent3, 0.0);
    }
}
